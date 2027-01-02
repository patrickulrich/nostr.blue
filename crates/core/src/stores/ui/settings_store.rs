use crate::platform::storage;
use crate::stores::blossom_store::BlossomServersStoreStoreExt;
use crate::stores::relay::wait_for_user_relays;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::{auth_store, blossom_store, nostr_client, theme_store};
/// NIP-78: Application Data Storage
/// Stores user settings on Nostr relays using kind 30078 events
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::{GlobalStore, Store};
use nostr_sdk::prelude::{Filter, FromBech32, Kind};
use serde::{Deserialize, Serialize};
use std::time::Duration;
/// localStorage key for settings cache
const SETTINGS_LOCAL_STORAGE_KEY: &str = "nostr_blue_settings";
/// Privacy policy for external Open Graph link previews.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkPreviewPolicy {
    /// Never auto-fetch previews; always require an explicit click.
    Never,
    /// Auto-fetch previews only for followed authors; click-to-load for strangers.
    #[default]
    FollowsOnly,
    /// Always auto-fetch link previews.
    Always,
}

/// 3-state NIP-36 sensitive content display policy.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveContentPolicy {
    /// Blur behind a click-to-reveal veil (default).
    #[default]
    Blur,
    /// Always render sensitive content without blurring.
    Show,
    /// Collapse sensitive content to a minimal 1-line disclosure bar.
    Hide,
}

impl SensitiveContentPolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Blur => "Blur by default",
            Self::Show => "Always show",
            Self::Hide => "Collapse",
        }
    }
}

pub use nostrblue_protocol::notification_policy::NotificationAudience;

/// Cross-device notification feed & alert preferences synced encrypted inside `UserPrefsBlob`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPreferences {
    /// Default audience scope on `/notifications` (`Everyone`, `Wot`, or `Following`).
    pub default_audience: NotificationAudience,
    /// Opt-in split tabs (`Following` | `Everyone`) on `/notifications`.
    pub split_following_everyone: bool,
    /// Bundle reactions, reposts, and zaps targeting the same post on the same day.
    #[serde(default = "default_true")]
    pub group_activity_bursts: bool,
    /// Include reaction notifications in the `/notifications` feed.
    #[serde(default = "default_true")]
    pub show_reactions_in_feed: bool,
    /// Route untrusted spam (hashtag stuffing, mention spraying, duplicate campaigns) out of the main inbox.
    #[serde(default = "default_true")]
    pub filter_untrusted_spam: bool,
    /// Per-category OS / browser alert toggles.
    #[serde(default = "default_true")]
    pub alert_replies: bool,
    #[serde(default = "default_true")]
    pub alert_mentions: bool,
    #[serde(default = "default_true")]
    pub alert_zaps: bool,
    #[serde(default = "default_true")]
    pub alert_dms: bool,
    #[serde(default = "default_true")]
    pub alert_calendar: bool,
    #[serde(default = "default_true")]
    pub alert_trades: bool,
    #[serde(default)]
    pub alert_reactions: bool,
    #[serde(default)]
    pub alert_reposts: bool,
    /// Audience filter for OS alerts (`Everyone`, `Wot`, or `Following`).
    #[serde(default)]
    pub alert_audience: NotificationAudience,
    /// Allow verified zaps (meeting `min_zap_sats_alert`) to bypass the WoT/Following OS alert gate.
    #[serde(default = "default_true")]
    pub alert_zap_exempt: bool,
    /// Minimum satoshis required for a zap to trigger an OS alert (`0` = all zaps).
    #[serde(default)]
    pub min_zap_sats_alert: u64,
    /// Suppress OS banners during local quiet hours.
    #[serde(default)]
    pub quiet_hours_enabled: bool,
    #[serde(default = "default_quiet_start")]
    pub quiet_hours_start: u8,
    #[serde(default = "default_quiet_end")]
    pub quiet_hours_end: u8,
    /// Mask sender names, note excerpts, and zap amounts on OS lock screens.
    #[serde(default)]
    pub hide_os_previews: bool,
}

fn default_quiet_start() -> u8 {
    22
}

fn default_quiet_end() -> u8 {
    7
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            default_audience: NotificationAudience::Everyone,
            split_following_everyone: false,
            group_activity_bursts: true,
            show_reactions_in_feed: true,
            filter_untrusted_spam: true,
            alert_replies: true,
            alert_mentions: true,
            alert_zaps: true,
            alert_dms: true,
            alert_calendar: true,
            alert_trades: true,
            alert_reactions: false,
            alert_reposts: false,
            alert_audience: NotificationAudience::Everyone,
            alert_zap_exempt: true,
            min_zap_sats_alert: 0,
            quiet_hours_enabled: false,
            quiet_hours_start: default_quiet_start(),
            quiet_hours_end: default_quiet_end(),
            hide_os_previews: false,
        }
    }
}

impl NotificationPreferences {
    pub fn to_policy_config(
        &self,
        os_alerts_enabled: bool,
    ) -> nostrblue_protocol::notification_policy::NotificationPolicyConfig {
        nostrblue_protocol::notification_policy::NotificationPolicyConfig {
            os_alerts_enabled,
            alert_replies: self.alert_replies,
            alert_mentions: self.alert_mentions,
            alert_zaps: self.alert_zaps,
            alert_dms: self.alert_dms,
            alert_calendar: self.alert_calendar,
            alert_trades: self.alert_trades,
            alert_reactions: self.alert_reactions,
            alert_reposts: self.alert_reposts,
            alert_audience: self.alert_audience,
            alert_zap_exempt: self.alert_zap_exempt,
            min_zap_sats_alert: self.min_zap_sats_alert,
            quiet_hours_enabled: self.quiet_hours_enabled,
            quiet_hours_start: self.quiet_hours_start,
            quiet_hours_end: self.quiet_hours_end,
            hide_os_previews: self.hide_os_previews,
        }
    }
}

/// Supported scripture traditions inside the unified `/faith` section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaithTradition {
    Bible,
    Quran,
}

impl FaithTradition {
    pub const ALL: &'static [Self] = &[Self::Bible, Self::Quran];

    pub fn id(self) -> &'static str {
        match self {
            Self::Bible => "bible",
            Self::Quran => "quran",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Bible => "Bible",
            Self::Quran => "Quran",
        }
    }

    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Bible => "Christian Scripture, study tools & verse fellowship",
            Self::Quran => "Noble Quran, Arabic recitation, translations & reflections",
        }
    }
}

/// Typography choice for the `/faith` scripture reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReaderFontFamily {
    #[default]
    Serif,
    Sans,
}

fn default_true() -> bool {
    true
}

fn default_reader_font_size() -> u8 {
    1
}

fn default_quran_display_mode() -> String {
    "translation".to_string()
}

fn default_faith_traditions() -> Vec<FaithTradition> {
    vec![FaithTradition::Bible]
}

/// Typography choice for `/articles` long-form reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArticleFontFamily {
    #[default]
    EditorialSerif,
    CleanSans,
}

/// Reading column measure for `/articles` detail reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArticleMeasure {
    Narrow,
    #[default]
    Balanced,
    Wide,
}

/// Reading background surface for `/articles` detail reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArticleSurface {
    #[default]
    Default,
    Paper,
}

/// Preferred layout mode for the `/articles` discovery hub.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArticlesViewMode {
    #[default]
    Editorial,
    Stream,
}

/// Preferred view mode for `/photos` (Path-inspired Visual Journal vs Contact Sheet Grid).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotosViewMode {
    #[default]
    Journal,
    Grid,
}

fn default_display_currency() -> String {
    "USD".to_string()
}

fn default_wallet_hub_default_view() -> String {
    "portfolio".to_string()
}

pub fn default_zap_preset_amounts() -> Vec<u64> {
    vec![21, 100, 500, 1_000, 5_000]
}

fn default_enabled_payment_rails() -> Vec<String> {
    use nostrblue_protocol::wallet_keys::rail_ids;
    vec![
        rail_ids::NWC.to_string(),
        rail_ids::WEBLN.to_string(),
        rail_ids::EXTERNAL_QR.to_string(),
        rail_ids::NIP_A3_PAYTO.to_string(),
    ]
}

/// Active on-chain Bitcoin L1 wallet mode inside `/wallet?asset=btc&wallet=onchain`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnchainBtcWalletMode {
    /// Default: BIP-84 Native SegWit v0 (`bc1q…`) derived from the 24-word Funding Key.
    #[default]
    FundingKey,
    /// Switchable: NIP-BC BIP-341 Taproot (`bc1p…`) derived from the Nostr identity pubkey.
    NipBc,
}

impl OnchainBtcWalletMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FundingKey => "funding_key",
            Self::NipBc => "nip_bc",
        }
    }

    pub fn from_value(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "nip_bc" | "nipbc" | "taproot" => Self::NipBc,
            _ => Self::FundingKey,
        }
    }
}

/// Multi-rail user payment configuration synced encrypted in `UserPrefsBlob` (kind 30078).
///
/// Users are never locked into a single wallet: they can enable any combination
/// of rails (e.g., Cashu + NWC + WebLN + QR + future funding-key coins), just one,
/// or turn payments off completely (`enabled = false` or `enabled_rails = []`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaymentPreferences {
    /// Master switch: users can turn payments completely on or off.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// True once explicitly configured via `/welcome` or `/settings/payments` so
    /// one-time legacy preference migration never overrides a deliberate setup.
    #[serde(default)]
    pub configured: bool,
    /// Independently toggled payment rails (string IDs from `wallet_keys::rail_ids`).
    /// Stored as strings so feature-restricted builds (e.g. Play Store) never strip
    /// rails authored on a full build when saving preferences.
    #[serde(default = "default_enabled_payment_rails")]
    pub enabled_rails: Vec<String>,
    /// Optional preference ordering across enabled rails. First ready rail is
    /// pre-highlighted at checkout/zaps, while all enabled rails stay selectable.
    #[serde(default)]
    pub spend_priority: Vec<String>,
    /// When true, always display the multi-wallet picker before paying instead of
    /// silently auto-firing the top rail.
    #[serde(default = "default_true")]
    pub ask_before_paying: bool,
    /// Preferred fiat currency for secondary price conversion (e.g., `"USD"`, `"EUR"`).
    #[serde(default = "default_display_currency")]
    pub display_currency: String,
    /// When true, mask wallet balances across `/wallet` and embedded workspaces (`••••`).
    #[serde(default)]
    pub hide_wallet_balances: bool,
    /// Landing view preference for `/wallet`: `"portfolio"` (Overview) or `"last"` (remember last asset).
    #[serde(default = "default_wallet_hub_default_view")]
    pub wallet_hub_default_view: String,
    /// Hide zero-balance wallets in `/wallet` Portfolio Overview.
    #[serde(default)]
    pub wallet_hub_hide_empty: bool,
    /// Customizable quick-zap & modal preset satoshi amounts.
    #[serde(default = "default_zap_preset_amounts")]
    pub zap_preset_amounts: Vec<u64>,
    /// Default zap visibility mode (`public`, `anonymous`, `private`, or `non_zap`).
    #[serde(default)]
    pub default_zap_visibility: crate::utils::nips::dip03::ZapVisibility,
    /// Enable 1-tap quick-zap using the first configured preset amount.
    #[serde(default)]
    pub quick_zap_enabled: bool,
    /// Default on-chain Bitcoin wallet mode (`funding_key` SegWit default vs `nip_bc` Taproot).
    #[serde(default)]
    pub onchain_btc_wallet_mode: OnchainBtcWalletMode,
    /// Optional custom Esplora REST API base URL (supports `.onion` over SOCKS5h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub esplora_endpoint: Option<String>,
    /// Opt-in Esplora verification of NIP-BC `kind:8333` on-chain zaps in feeds/notifications.
    #[serde(default)]
    pub enable_onchain_zap_verification: bool,
    /// Explicit user opt-in accepting self-custodial Bitcoin L1 wallet terms (gates Esplora polling).
    #[serde(default)]
    pub accept_btc_onchain_terms: bool,
}

impl Default for PaymentPreferences {
    fn default() -> Self {
        let rails = default_enabled_payment_rails();
        Self {
            enabled: true,
            configured: false,
            spend_priority: rails.clone(),
            enabled_rails: rails,
            ask_before_paying: true,
            display_currency: default_display_currency(),
            hide_wallet_balances: false,
            wallet_hub_default_view: default_wallet_hub_default_view(),
            wallet_hub_hide_empty: false,
            zap_preset_amounts: default_zap_preset_amounts(),
            default_zap_visibility: crate::utils::nips::dip03::ZapVisibility::Public,
            quick_zap_enabled: false,
            onchain_btc_wallet_mode: OnchainBtcWalletMode::FundingKey,
            esplora_endpoint: None,
            enable_onchain_zap_verification: false,
            accept_btc_onchain_terms: false,
        }
    }
}

impl PaymentPreferences {
    /// Return true if a rail ID is supported by the current compile-time feature set.
    pub fn is_rail_supported_in_build(rail_id: &str) -> bool {
        use nostrblue_protocol::wallet_keys::rail_ids;
        match rail_id {
            rail_ids::CASHU_DIRECT | rail_ids::CASHU_LIGHTNING => cfg!(feature = "cashu"),
            rail_ids::SPARK => cfg!(feature = "spark"),
            rail_ids::BTC_ONCHAIN_FUNDING | rail_ids::BTC_ONCHAIN_NIPBC => cfg!(feature = "btc"),
            rail_ids::CLINK_DEBIT => cfg!(any(
                feature = "cashu",
                feature = "scruple",
                feature = "bch",
                feature = "spark",
                feature = "btc"
            )),
            rail_ids::SCRUPLE_ECASH | rail_ids::SCRUPLE_ONCHAIN => cfg!(feature = "scruple"),
            rail_ids::BCH_ONCHAIN => cfg!(feature = "bch"),
            rail_ids::WEBLN => cfg!(feature = "web"),
            rail_ids::NWC
            | rail_ids::EXTERNAL_QR
            | rail_ids::NIP_A3_PAYTO
            | rail_ids::PAY_LATER => true,
            // Unknown or future rails are stored forward-compatibly but not executable yet.
            _ => false,
        }
    }

    /// Sensible default build-supported rails when enabling an asset from scratch.
    pub fn default_build_rails_for_asset(
        asset: nostrblue_protocol::wallet_keys::PaymentAssetKind,
    ) -> Vec<String> {
        use nostrblue_protocol::wallet_keys::{rail_ids, PaymentAssetKind};
        match asset {
            PaymentAssetKind::BtcSats => vec![
                #[cfg(feature = "spark")]
                rail_ids::SPARK.to_string(),
                #[cfg(feature = "cashu")]
                rail_ids::CASHU_DIRECT.to_string(),
                #[cfg(feature = "cashu")]
                rail_ids::CASHU_LIGHTNING.to_string(),
                rail_ids::NWC.to_string(),
                #[cfg(feature = "web")]
                rail_ids::WEBLN.to_string(),
                rail_ids::EXTERNAL_QR.to_string(),
            ],
            PaymentAssetKind::ScrupleGrains => {
                #[cfg(feature = "scruple")]
                {
                    vec![
                        rail_ids::SCRUPLE_ECASH.to_string(),
                        rail_ids::SCRUPLE_ONCHAIN.to_string(),
                    ]
                }
                #[cfg(not(feature = "scruple"))]
                {
                    Vec::new()
                }
            }
            PaymentAssetKind::BchSats => {
                #[cfg(feature = "bch")]
                {
                    vec![rail_ids::BCH_ONCHAIN.to_string()]
                }
                #[cfg(not(feature = "bch"))]
                {
                    Vec::new()
                }
            }
            PaymentAssetKind::MultiAsset => vec![rail_ids::NIP_A3_PAYTO.to_string()],
        }
    }

    /// Resolve the effective ordered list of enabled, build-supported rails,
    /// honoring legacy `cashu_wallet_auto_load` / `payment_method_preference`
    /// when `configured == false`.
    pub fn effective_ordered_rails(&self, settings: &AppSettings) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        use nostrblue_protocol::wallet_keys::rail_ids;
        let mut active: Vec<String> = if self.configured {
            self.enabled_rails.clone()
        } else {
            let mut inferred = self.enabled_rails.clone();
            if settings.cashu_wallet_auto_load {
                for id in [rail_ids::CASHU_DIRECT, rail_ids::CASHU_LIGHTNING] {
                    if !inferred.iter().any(|r| r == id) {
                        inferred.insert(0, id.to_string());
                    }
                }
            }
            if settings.payment_method_preference == "manual_only" {
                inferred.retain(|r| r == rail_ids::EXTERNAL_QR || r == rail_ids::NIP_A3_PAYTO);
            }
            inferred
        };

        active.retain(|id| Self::is_rail_supported_in_build(id));

        // Sort according to `spend_priority` (with legacy preference boost if unconfigured).
        let mut ordered: Vec<String> = Vec::with_capacity(active.len());
        if !self.configured {
            match settings.payment_method_preference.as_str() {
                "cashu_first" => {
                    for id in [rail_ids::CASHU_DIRECT, rail_ids::CASHU_LIGHTNING] {
                        if active.iter().any(|r| r == id) && !ordered.iter().any(|r| r == id) {
                            ordered.push(id.to_string());
                        }
                    }
                }
                "spark_first" if active.iter().any(|r| r == rail_ids::SPARK) => {
                    ordered.push(rail_ids::SPARK.to_string());
                }
                "webln_first" if active.iter().any(|r| r == rail_ids::WEBLN) => {
                    ordered.push(rail_ids::WEBLN.to_string());
                }
                _ => {}
            }
        }
        for id in &self.spend_priority {
            if active.iter().any(|r| r == id) && !ordered.iter().any(|r| r == id) {
                ordered.push(id.clone());
            }
        }
        for id in active {
            if !ordered.contains(&id) {
                ordered.push(id);
            }
        }
        ordered
    }

    /// Resolve the effective ordered list of enabled, build-supported rails
    /// belonging strictly to `asset`.
    pub fn effective_ordered_rails_for_asset(
        &self,
        asset: nostrblue_protocol::wallet_keys::PaymentAssetKind,
        settings: &AppSettings,
    ) -> Vec<String> {
        use nostrblue_protocol::wallet_keys::asset_for_rail;
        self.effective_ordered_rails(settings)
            .into_iter()
            .filter(|id| asset_for_rail(id) == Some(asset))
            .collect()
    }

    /// Return true if payments are enabled and at least one build-supported rail
    /// for `asset` is active.
    pub fn is_asset_enabled(
        &self,
        asset: nostrblue_protocol::wallet_keys::PaymentAssetKind,
        settings: &AppSettings,
    ) -> bool {
        !self
            .effective_ordered_rails_for_asset(asset, settings)
            .is_empty()
    }

    /// Toggle all build-supported rails for `asset` on or off while preserving
    /// any compiled-out rails for cross-device sync (e.g., `playstore` never
    /// strips desktop/FOSS Cashu, WebLN, or Scruple rails).
    pub fn apply_asset_toggle(
        &mut self,
        asset: nostrblue_protocol::wallet_keys::PaymentAssetKind,
        enabled: bool,
        restore_rails: Option<&[String]>,
    ) {
        use nostrblue_protocol::wallet_keys::asset_for_rail;
        if enabled {
            self.enabled = true;
            let restored: Vec<String> = restore_rails
                .map(|list| {
                    list.iter()
                        .filter(|id| {
                            asset_for_rail(id) == Some(asset)
                                && Self::is_rail_supported_in_build(id)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let to_enable = if restored.is_empty() {
                Self::default_build_rails_for_asset(asset)
            } else {
                restored
            };
            for id in to_enable {
                if !self.enabled_rails.contains(&id) {
                    self.enabled_rails.push(id.clone());
                }
                if !self.spend_priority.contains(&id) {
                    self.spend_priority.push(id);
                }
            }
        } else {
            let should_remove = |id: &String| {
                asset_for_rail(id) == Some(asset) && Self::is_rail_supported_in_build(id)
            };
            self.enabled_rails.retain(|id| !should_remove(id));
            self.spend_priority.retain(|id| !should_remove(id));
        }
    }

    /// Swap `rail_id` strictly with the previous or next build-supported rail in
    /// the same settlement asset, skipping interleaved other-asset or compiled-out
    /// rails so every Up/Down click moves the visible row by one slot.
    pub fn move_rail_priority_within_asset(&mut self, rail_id: &str, move_up: bool) {
        use nostrblue_protocol::wallet_keys::asset_for_rail;
        for id in &self.enabled_rails {
            if !self.spend_priority.contains(id) {
                self.spend_priority.push(id.clone());
            }
        }
        let target_asset = asset_for_rail(rail_id);
        let group_indices: Vec<usize> = self
            .spend_priority
            .iter()
            .enumerate()
            .filter(|(_, id)| {
                self.enabled_rails.contains(id)
                    && Self::is_rail_supported_in_build(id)
                    && (target_asset.is_none() || asset_for_rail(id) == target_asset)
            })
            .map(|(idx, _)| idx)
            .collect();
        if let Some(pos) = group_indices
            .iter()
            .position(|&idx| self.spend_priority[idx] == rail_id)
        {
            if move_up && pos > 0 {
                self.spend_priority
                    .swap(group_indices[pos], group_indices[pos - 1]);
            } else if !move_up && pos + 1 < group_indices.len() {
                self.spend_priority
                    .swap(group_indices[pos], group_indices[pos + 1]);
            }
        }
    }

    /// Merge `/welcome` Step 3 selections into `self`, replacing only build-supported
    /// rails while preserving compiled-out rails synced from other platforms/builds.
    pub fn merge_welcome_selection(&mut self, enabled: bool, selected_build_rails: Vec<String>) {
        let mut preserved_other_build: Vec<String> = self
            .enabled_rails
            .iter()
            .filter(|id| !Self::is_rail_supported_in_build(id))
            .cloned()
            .collect();
        let mut next_enabled: Vec<String> = Vec::new();
        for id in selected_build_rails {
            if Self::is_rail_supported_in_build(&id) && !next_enabled.contains(&id) {
                next_enabled.push(id);
            }
        }
        for id in preserved_other_build.drain(..) {
            if !next_enabled.contains(&id) {
                next_enabled.push(id);
            }
        }

        let mut next_priority: Vec<String> = Vec::with_capacity(next_enabled.len());
        if self.configured {
            for id in &self.spend_priority {
                if next_enabled.contains(id) && !next_priority.contains(id) {
                    next_priority.push(id.clone());
                }
            }
        }
        for id in &next_enabled {
            if !next_priority.contains(id) {
                next_priority.push(id.clone());
            }
        }

        self.enabled = enabled;
        self.configured = true;
        self.enabled_rails = next_enabled;
        self.spend_priority = next_priority;
    }

    /// Derive the legacy `payment_method_preference` mirror strictly from the
    /// highest-priority Bitcoin (`BtcSats`) rail so non-BTC assets never skew
    /// Bitcoin zap/checkout fallback behavior.
    pub fn derive_legacy_payment_method_preference(&self) -> String {
        use nostrblue_protocol::wallet_keys::{asset_for_rail, rail_ids, PaymentAssetKind};
        if !self.enabled || self.enabled_rails.is_empty() {
            return "manual_only".to_string();
        }
        if self.ask_before_paying {
            return "always_ask".to_string();
        }
        let top_btc = self
            .spend_priority
            .iter()
            .chain(self.enabled_rails.iter())
            .find(|id| {
                self.enabled_rails.contains(id)
                    && asset_for_rail(id) == Some(PaymentAssetKind::BtcSats)
            })
            .map(String::as_str);
        match top_btc {
            Some(rail_ids::SPARK) => "spark_first".to_string(),
            Some(rail_ids::CASHU_DIRECT | rail_ids::CASHU_LIGHTNING) => "cashu_first".to_string(),
            Some(rail_ids::WEBLN) => "webln_first".to_string(),
            Some(rail_ids::NWC) => "nwc_first".to_string(),
            Some(rail_ids::EXTERNAL_QR) | None => "manual_only".to_string(),
            _ => "nwc_first".to_string(),
        }
    }
}

/// Lookahead prefetch policy for `/videos/verts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VertsPrefetchMode {
    /// Adaptive bounded lookahead (default): respects browser Save-Data, Android
    /// metered cellular, active native SOCKS5/Tor full proxy, and low-bandwidth links.
    #[default]
    Auto,
    /// Prefetch only on unmetered / Wi-Fi / fast connections.
    WifiOnly,
    /// Disable speculative lookahead beyond active + gentle next-slide warm-up.
    Off,
}

fn default_verts_playback_speed_pct() -> u16 {
    100
}

/// Synced preferences for `/videos` and `/videos/verts` playback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    /// Persist muted preference across Verts playback sessions.
    pub verts_muted: bool,
    /// Auto-advance to the next short when a Vert ends (`false` = loop current short).
    pub verts_auto_advance: bool,
    /// Show closed captions when a video provides caption tracks.
    pub captions_enabled: bool,
    /// Preferred default Verts feed source (`"following"`, `"discover"`, etc.; empty = smart default).
    pub verts_default_source: String,
    /// Partition discovery Verts feeds so unseen clips appear before previously watched ones.
    #[serde(default = "default_true")]
    pub verts_unseen_first: bool,
    /// Adaptive lookahead prefetch policy (`auto`, `wifi_only`, or `off`).
    #[serde(default)]
    pub verts_prefetch_mode: VertsPrefetchMode,
    /// Discrete Verts playback speed as an integer percentage (`50`..=`200`, default `100` = 1.0x).
    #[serde(default = "default_verts_playback_speed_pct")]
    pub verts_playback_speed_pct: u16,
    /// Opt-in loop overlay showing the top-ranked comment after a short finishes one loop.
    /// Mutually exclusive with `verts_auto_advance`.
    #[serde(default)]
    pub verts_show_top_comment: bool,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            verts_muted: false,
            verts_auto_advance: false,
            captions_enabled: false,
            verts_default_source: String::new(),
            verts_unseen_first: true,
            verts_prefetch_mode: VertsPrefetchMode::Auto,
            verts_playback_speed_pct: 100,
            verts_show_top_comment: false,
        }
    }
}

impl VideoSettings {
    /// Clamped playback rate multiplier (`0.5`..=`2.0`) derived from `verts_playback_speed_pct`.
    pub fn verts_playback_rate(&self) -> f64 {
        let clamped = match self.verts_playback_speed_pct {
            0..=62 => 50,
            63..=87 => 75,
            88..=112 => 100,
            113..=137 => 125,
            138..=175 => 150,
            _ => 200,
        };
        clamped as f64 / 100.0
    }
}

/// Preferred reading flow for multi-section NKBIP-01 publications.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationReadingFlow {
    /// Read one chapter/section at a time with Prev/Next navigation (default).
    #[default]
    Chapters,
    /// Render all sections in a single continuous vertical scroll.
    Continuous,
}

/// Synced preferences for `/articles` discovery and long-form reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArticleReaderPrefs {
    /// 0 = Compact (16px), 1 = Standard (18px, default), 2 = Large (20px), 3 = Extra Large (22px).
    #[serde(default = "default_reader_font_size")]
    pub font_size: u8,
    #[serde(default)]
    pub font_family: ArticleFontFamily,
    #[serde(default)]
    pub measure: ArticleMeasure,
    #[serde(default)]
    pub surface: ArticleSurface,
    #[serde(default)]
    pub drop_cap: bool,
    #[serde(default = "default_true")]
    pub show_inline_highlights: bool,
    #[serde(default)]
    pub view_mode: ArticlesViewMode,
    #[serde(default)]
    pub publication_reading_flow: PublicationReadingFlow,
}

impl Default for ArticleReaderPrefs {
    fn default() -> Self {
        Self {
            font_size: default_reader_font_size(),
            font_family: ArticleFontFamily::EditorialSerif,
            measure: ArticleMeasure::Balanced,
            surface: ArticleSurface::Default,
            drop_cap: false,
            show_inline_highlights: true,
            view_mode: ArticlesViewMode::Editorial,
            publication_reading_flow: PublicationReadingFlow::Chapters,
        }
    }
}

/// Reader typography & display preferences synced across devices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaithReaderPrefs {
    /// 0 = Compact, 1 = Standard (default), 2 = Large, 3 = Extra Large.
    #[serde(default = "default_reader_font_size")]
    pub font_size: u8,
    #[serde(default)]
    pub font_family: ReaderFontFamily,
    #[serde(default = "default_true")]
    pub show_verse_numbers: bool,
    #[serde(default = "default_true")]
    pub show_red_letter: bool,
    #[serde(default = "default_true")]
    pub show_community_highlights: bool,
    #[serde(default = "default_true")]
    pub auto_follow_audio: bool,
    /// `"arabic"` | `"translation"` | `"both"`.
    #[serde(default = "default_quran_display_mode")]
    pub quran_display_mode: String,
    /// Remembers whether the user last saved a highlight privately (encrypted)
    /// or publicly (NIP-84).
    #[serde(default)]
    pub default_highlight_private: bool,
    /// Preferred Bible audio narrator (e.g. "hays", "gilbert").
    #[serde(default)]
    pub preferred_bible_reader: Option<String>,
    /// Preferred Quran reciter edition identifier (e.g. "ar.alafasy").
    #[serde(default)]
    pub preferred_quran_reciter: Option<String>,
    /// Opt-in: automatically navigate the Bible reader when prefetched audio advances chapters.
    #[serde(default)]
    pub auto_advance_reader_with_audio: bool,
}

impl Default for FaithReaderPrefs {
    fn default() -> Self {
        Self {
            font_size: default_reader_font_size(),
            font_family: ReaderFontFamily::Serif,
            show_verse_numbers: true,
            show_red_letter: true,
            show_community_highlights: true,
            auto_follow_audio: true,
            quran_display_mode: default_quran_display_mode(),
            default_highlight_private: false,
            preferred_bible_reader: None,
            preferred_quran_reciter: None,
            auto_advance_reader_with_audio: false,
        }
    }
}

/// User configuration for the unified `/faith` section (Bible / Quran).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaithSettings {
    /// Whether `/faith` appears in navigation.
    #[serde(default)]
    pub enabled: bool,
    /// Set once the user explicitly configures Faith (via Welcome or Settings)
    /// so one-time legacy migration never overrides a deliberate off choice.
    #[serde(default)]
    pub configured: bool,
    /// Which faith tradition(s) the user enabled.
    #[serde(default = "default_faith_traditions")]
    pub traditions: Vec<FaithTradition>,
    /// Preferred landing tradition when multiple are enabled.
    #[serde(default)]
    pub primary_tradition: Option<FaithTradition>,
    /// Reader typography and study preferences.
    #[serde(default)]
    pub reader: FaithReaderPrefs,
}

impl Default for FaithSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            configured: false,
            traditions: default_faith_traditions(),
            primary_tradition: None,
            reader: FaithReaderPrefs::default(),
        }
    }
}

impl FaithSettings {
    pub fn is_active(&self) -> bool {
        self.enabled && !self.traditions.is_empty()
    }

    pub fn has(&self, tradition: FaithTradition) -> bool {
        self.traditions.contains(&tradition)
    }

    pub fn has_bible(&self) -> bool {
        self.has(FaithTradition::Bible)
    }

    pub fn has_quran(&self) -> bool {
        self.has(FaithTradition::Quran)
    }

    pub fn is_bible_only(&self) -> bool {
        self.has_bible() && !self.has_quran()
    }

    pub fn is_quran_only(&self) -> bool {
        self.has_quran() && !self.has_bible()
    }

    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    pub fn has_both(&self) -> bool {
        self.has_bible() && self.has_quran()
    }

    #[cfg_attr(not(feature = "scripture"), allow(dead_code))]
    pub fn effective_primary(&self) -> FaithTradition {
        if let Some(p) = self.primary_tradition
            && self.traditions.contains(&p)
        {
            return p;
        }
        self.traditions
            .first()
            .copied()
            .unwrap_or(FaithTradition::Bible)
    }
}

/// App settings stored on Nostr via encrypted NIP-78 user preferences.
/// Note: Relay configuration is now stored via NIP-65 (kind 10002) and NIP-17 (kind 10050)
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Store)]
pub struct AppSettings {
    pub theme: String,
    #[serde(default)]
    pub blossom_servers: Vec<String>,
    #[serde(default)]
    pub sync_notifications: bool,
    #[serde(default)]
    pub payment_method_preference: String,
    #[serde(default = "default_mempool_endpoint")]
    pub mempool_endpoint: String,
    #[serde(default = "default_publish_client_tag")]
    pub publish_client_tag: bool,
    #[serde(default = "default_enable_negentropy_sync")]
    pub enable_negentropy_sync: bool,
    #[serde(default = "default_negentropy_sync_interval_minutes")]
    pub negentropy_sync_interval_minutes: u32,
    #[serde(default)]
    pub cashu_wallet_auto_load: bool,
    #[serde(default)]
    pub show_sensitive_content: bool,
    /// 3-state NIP-36 sensitive content policy (`None` falls back to legacy `show_sensitive_content`).
    #[serde(default)]
    pub sensitive_content_policy: Option<SensitiveContentPolicy>,
    /// Client-side anti-spam filtering for untrusted accounts (`anti_spam.rs`).
    #[serde(default = "default_true")]
    pub anti_spam_enabled: bool,
    /// Display warning banners on posts/profiles reported by direct follows (NIP-56).
    #[serde(default = "default_true")]
    pub warn_follow_reports: bool,
    /// Collapse notes reported by at least `N` distinct follows behind a tap-to-reveal shield (`0` = banner only).
    #[serde(default)]
    pub follow_report_collapse_threshold: u8,
    /// Hide untrusted replies posted faster than `N` seconds after the parent event (`0` = disabled).
    #[serde(default)]
    pub hide_replies_faster_than_secs: u16,
    /// Notification feed display, OS alert categories, quiet hours, and lock-screen privacy.
    #[serde(default)]
    pub notifications: NotificationPreferences,
    /// External link preview fetching policy (privacy control against IP leaks).
    #[serde(default)]
    pub link_preview_policy: LinkPreviewPolicy,
    /// Optional SOCKS5 / Tor proxy URL for native builds (e.g. `socks5h://127.0.0.1:9050`).
    #[serde(default)]
    pub proxy_url: Option<String>,
    /// Send a view receipt to each story's author when watching their
    /// stories. Off by default: publishing viewing activity is an explicit
    /// choice.
    #[serde(default)]
    pub story_view_receipts: bool,
    /// Workout distance/elevation/weight units: "auto", "metric", or
    /// "imperial". Auto resolves from the viewer's locale.
    #[serde(default)]
    pub workout_units: String,
    /// Display language override: `None` (legacy unset), `Some("auto")`, or an
    /// ISO-639-1 code (`"en"`, `"es"`, `"it"`, `"de"`, `"fr"`).
    #[serde(default)]
    pub locale: Option<String>,
    /// Enable Brainstorm Web-of-Trust ranking (ORE API & NIP-50 observer lens).
    #[serde(default = "default_enable_brainstorm_wot")]
    pub enable_brainstorm_wot: bool,
    /// Minimum Web-of-Trust score (`0..=100`) required for a non-followed
    /// account to be considered trusted in WoT filters and badges.
    #[serde(default = "default_wot_min_score")]
    pub wot_min_score: u8,
    /// Automatically mirror uploaded public media to backup Blossom servers
    /// via BUD-04 `/mirror` (only when using a local signer; never mirrors
    /// encrypted DM/MLS blobs).
    #[serde(default = "default_blossom_auto_mirror")]
    pub blossom_auto_mirror: bool,
    /// Explicitly user-consented hosts allowed for reactive BUD-11 `401` `t=get` read-auth
    /// (lowercase hostnames without port; configured Blossom servers are allowed automatically).
    #[serde(default)]
    pub blossom_read_auth_hosts: Vec<String>,
    /// Push notification protocol configuration (NIP-XX, HTTP Push Relay, MIP-05 Marmot v2).
    #[serde(default)]
    pub push: PushPreferences,
    /// WebRTC audio/video calling preferences (NIP-AC). Opt-in by default.
    #[serde(default)]
    pub calls: CallPreferences,
    /// User-saved search queries synced encrypted in `UserPrefsBlob`.
    #[serde(default)]
    pub saved_searches: Vec<SavedSearchPref>,
    /// Unified `/faith` section settings (enabled state, tradition selections,
    /// and scripture reader preferences).
    #[serde(default)]
    pub faith: FaithSettings,
    #[serde(default)]
    pub maps: crate::stores::map_store::MapSettings,
    /// Personal `/calendar` & `/events` preferences (week start, 12h/24h,
    /// default view, reminder lead time, subscribed calendars, optional source
    /// layers, event relays, and external `.ics` feeds).
    #[serde(default)]
    pub calendar: CalendarSettings,
    /// Home feed content-type toggles & user-authored custom feeds.
    #[serde(default)]
    pub home_feed: crate::feed_definition::HomeFeedSettings,
    /// Long-form `/articles` reader typography, surface, and hub view preferences.
    #[serde(default)]
    pub articles: ArticleReaderPrefs,
    /// Preferred `/photos` layout (`journal` or `grid`).
    #[serde(default)]
    pub photos_view_mode: PhotosViewMode,
    /// Video & Verts playback preferences (auto-advance, mute, captions, default feed).
    #[serde(default)]
    pub video: VideoSettings,
    /// Multi-rail user payment & wallet preferences (managed at `/settings/payments` & `/welcome`).
    #[serde(default)]
    pub payments: PaymentPreferences,
    #[serde(default)]
    pub version: u32,
}

/// Encrypted push notification settings (NIP-XX, HTTP Push Relay, and MIP-05 Marmot v2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushPreferences {
    /// Enable push notification registration on supported platforms.
    pub enabled: bool,
    /// Optional HTTP Push Relay base URL (`https://...`) for signed kind-22242 registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_push_relay_url: Option<String>,
    /// Optional NIP-XX push server pubkey (64-char hex) for kind-3079/3080/3083 control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nip_xx_server_pubkey: Option<String>,
    /// Optional NIP-XX push relay URL (`wss://...`) for kind-3079 control events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nip_xx_relay_url: Option<String>,
    /// Optional MIP-05 `marmot-push-v2` push server pubkey (64-char hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marmot_push_server_pubkey: Option<String>,
    /// Optional MIP-05 `marmot-push-v2` X-Wing / KEM public key (hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marmot_push_server_kem_pk: Option<String>,
    /// Optional MIP-05 `marmot-push-v2` server key ID (hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marmot_push_server_key_id: Option<String>,
    /// Optional MIP-05 `marmot-push-v2` relay hint (`wss://...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marmot_push_relay_hint: Option<String>,
}

/// Caller allowlist policy for incoming NIP-AC WebRTC calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallAllowlist {
    /// Only accounts the user follows can ring.
    #[default]
    FollowingOnly,
    /// Follows and accounts with an existing known DM conversation can ring.
    KnownContacts,
    /// Any valid Nostr pubkey (not muted/blocked) can ring.
    Everyone,
}

impl CallAllowlist {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FollowingOnly => "following_only",
            Self::KnownContacts => "known_contacts",
            Self::Everyone => "everyone",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "known_contacts" => Self::KnownContacts,
            "everyone" => Self::Everyone,
            _ => Self::FollowingOnly,
        }
    }
}

/// Custom STUN/TURN ICE server configuration for WebRTC NIP-AC calls.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CallIceServer {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Encrypted WebRTC calling preferences (NIP-AC).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CallPreferences {
    /// Opt-in gate for incoming NIP-AC signaling subscription (`kind:21059`).
    pub calls_enabled: bool,
    /// Who is allowed to ring this device.
    pub allowlist: CallAllowlist,
    /// Force `iceTransportPolicy: "relay"` (TURN-only) to prevent P2P IP leaks.
    pub force_relay_only: bool,
    /// Optional user-configured STUN/TURN servers (normalized `stun:`/`turn:`/`turns:` URLs).
    pub custom_ice_servers: Vec<CallIceServer>,
}

/// Encrypted saved search query persisted in `UserPrefsBlob`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedSearchPref {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub created_at: u64,
}

/// Preferred `/calendar` view mode (remembers last chosen view).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CalendarViewPref {
    Day,
    #[default]
    Week,
    Month,
    Agenda,
}

/// Subscribed Kind-31924 calendar collection preference (color + visibility).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscribedCalendarPref {
    pub coordinate: String,
    pub label: Option<String>,
    pub color: String,
    pub visible: bool,
}

impl Default for SubscribedCalendarPref {
    fn default() -> Self {
        Self {
            coordinate: String::new(),
            label: None,
            color: "#3b82f6".to_string(),
            visible: true,
        }
    }
}

/// External read-only `.ics` calendar URL subscription preference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalIcsFeedPref {
    pub id: String,
    pub name: String,
    pub url: String,
    pub color: String,
    pub enabled: bool,
}

impl Default for ExternalIcsFeedPref {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            url: String::new(),
            color: "#0ea5e9".to_string(),
            enabled: true,
        }
    }
}

/// Toggleable personal & optional event source layers on `/calendar`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarLayerVisibility {
    #[serde(default = "default_true")]
    pub hosting: bool,
    #[serde(default = "default_true")]
    pub going: bool,
    #[serde(default = "default_true")]
    pub maybe: bool,
    #[serde(default = "default_true")]
    pub pending_invites: bool,
    #[serde(default = "default_true")]
    pub saved: bool,
    #[serde(default)]
    pub nip29_groups: bool,
    #[serde(default)]
    pub marmot_groups: bool,
    #[serde(default)]
    pub following: bool,
    #[serde(default)]
    pub busy_blocks: bool,
}

impl Default for CalendarLayerVisibility {
    fn default() -> Self {
        Self {
            hosting: true,
            going: true,
            maybe: true,
            pending_invites: true,
            saved: true,
            nip29_groups: false,
            marmot_groups: false,
            following: false,
            busy_blocks: false,
        }
    }
}

fn default_reminder_lead_minutes() -> Option<u32> {
    Some(15)
}

/// Encrypted cross-device `/calendar` and `/events` settings stored in `UserPrefsBlob`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarSettings {
    /// First day of the week (default: Monday; editable to Sunday / Saturday).
    pub week_starts_on: crate::utils::calendar_time::WeekStart,
    /// Clock format: `false` = 12-hour standard (default), `true` = 24-hour.
    pub use_24h_time: bool,
    /// Default / last-remembered `/calendar` view mode (default: Week).
    pub default_view: CalendarViewPref,
    /// Lead time in minutes before event start for OS reminders (`None` = off; default: 15m).
    #[serde(default = "default_reminder_lead_minutes")]
    pub reminder_lead_minutes: Option<u32>,
    /// Subscribed Kind-31924 calendar collections with custom color & visibility.
    #[serde(default)]
    pub subscribed_calendars: Vec<SubscribedCalendarPref>,
    /// Toggleable personal and optional source layers on `/calendar`.
    #[serde(default)]
    pub layer_visibility: CalendarLayerVisibility,
    /// Query GOSSIP-only community event relays on `/events` Discover (default: `true`).
    #[serde(default = "default_true")]
    pub use_community_event_relays: bool,
    /// Optional user-saved custom event relay URLs.
    #[serde(default)]
    pub custom_event_relays: Vec<String>,
    /// Optional external read-only `.ics` URL feeds overlaid on `/calendar`.
    #[serde(default)]
    pub external_ics_feeds: Vec<ExternalIcsFeedPref>,
}

impl Default for CalendarSettings {
    fn default() -> Self {
        Self {
            week_starts_on: crate::utils::calendar_time::WeekStart::Monday,
            use_24h_time: false,
            default_view: CalendarViewPref::Week,
            reminder_lead_minutes: Some(15),
            subscribed_calendars: Vec::new(),
            layer_visibility: CalendarLayerVisibility::default(),
            use_community_event_relays: true,
            custom_event_relays: Vec::new(),
            external_ics_feeds: Vec::new(),
        }
    }
}
fn default_enable_brainstorm_wot() -> bool {
    true
}
fn default_wot_min_score() -> u8 {
    25
}
fn default_blossom_auto_mirror() -> bool {
    true
}
pub fn default_mempool_endpoint() -> String {
    crate::services::mempool::DEFAULT_ENDPOINT.to_string()
}
fn default_publish_client_tag() -> bool {
    true
}

fn default_enable_negentropy_sync() -> bool {
    true
}

fn default_negentropy_sync_interval_minutes() -> u32 {
    5
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            blossom_servers: vec![blossom_store::DEFAULT_SERVER.to_string()],
            sync_notifications: false,
            payment_method_preference: "nwc_first".to_string(),
            mempool_endpoint: default_mempool_endpoint(),
            publish_client_tag: default_publish_client_tag(),
            enable_negentropy_sync: default_enable_negentropy_sync(),
            negentropy_sync_interval_minutes: default_negentropy_sync_interval_minutes(),
            cashu_wallet_auto_load: false,
            show_sensitive_content: false,
            sensitive_content_policy: None,
            anti_spam_enabled: true,
            warn_follow_reports: true,
            follow_report_collapse_threshold: 0,
            hide_replies_faster_than_secs: 0,
            notifications: NotificationPreferences::default(),
            link_preview_policy: LinkPreviewPolicy::FollowsOnly,
            proxy_url: None,
            story_view_receipts: false,
            workout_units: String::new(),
            locale: None,
            enable_brainstorm_wot: default_enable_brainstorm_wot(),
            wot_min_score: default_wot_min_score(),
            blossom_auto_mirror: default_blossom_auto_mirror(),
            blossom_read_auth_hosts: Vec::new(),
            push: PushPreferences::default(),
            calls: CallPreferences::default(),
            saved_searches: Vec::new(),
            faith: FaithSettings::default(),
            maps: Default::default(),
            calendar: CalendarSettings::default(),
            home_feed: crate::feed_definition::HomeFeedSettings::default(),
            articles: ArticleReaderPrefs::default(),
            photos_view_mode: PhotosViewMode::default(),
            video: VideoSettings::default(),
            payments: PaymentPreferences::default(),
            version: 7,
        }
    }
}
/// NIP-78 kind for arbitrary custom app data
const APP_DATA_KIND: u16 = 30078;
/// D tag identifier for nostr.blue settings
const SETTINGS_D_TAG: &str = "nostr.blue/settings";
/// Dedicated device-local storage key for the native SOCKS5/Tor proxy URL.
/// Never synced to relays via NIP-78 and never cleared on account logout.
const DEVICE_PROXY_URL_KEY: &str = "nostr_blue_device_proxy_url";
/// Device-local master toggle for OS / browser alerts on this device.
const DEVICE_OS_ALERTS_KEY: &str = "nostr_blue_device_os_alerts_enabled";
/// Device-local opt-in for Android's background relay foreground service.
const DEVICE_ANDROID_BG_RELAY_KEY: &str = "nostr_blue_android_bg_relay_service";
/// Device-local flag remembering dismissal of the notification permission banner.
const DEVICE_NOTIF_PERM_DISMISSED_KEY: &str = "nostr_blue_notif_perm_banner_dismissed";

static DEVICE_OS_ALERTS_CACHE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);
static DEVICE_OS_ALERTS_LOADED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl AppSettings {
    /// Resolve the effective 3-state NIP-36 sensitive content policy, migrating
    /// legacy `show_sensitive_content` transparently.
    pub fn effective_sensitive_content_policy(&self) -> SensitiveContentPolicy {
        self.sensitive_content_policy.unwrap_or(if self.show_sensitive_content {
            SensitiveContentPolicy::Show
        } else {
            SensitiveContentPolicy::Blur
        })
    }
}

/// Whether OS / browser notifications are enabled on THIS device (default: `true`).
pub fn load_device_os_alerts_enabled() -> bool {
    use std::sync::atomic::Ordering;
    if !DEVICE_OS_ALERTS_LOADED.load(Ordering::Acquire) {
        let val = storage::get::<bool>(DEVICE_OS_ALERTS_KEY).unwrap_or(true);
        DEVICE_OS_ALERTS_CACHE.store(val, Ordering::Release);
        DEVICE_OS_ALERTS_LOADED.store(true, Ordering::Release);
    }
    DEVICE_OS_ALERTS_CACHE.load(Ordering::Acquire)
}

/// Persist the device-local master OS alert toggle.
pub fn set_device_os_alerts_enabled(enabled: bool) {
    use std::sync::atomic::Ordering;
    DEVICE_OS_ALERTS_CACHE.store(enabled, Ordering::Release);
    DEVICE_OS_ALERTS_LOADED.store(true, Ordering::Release);
    let _ = storage::set(DEVICE_OS_ALERTS_KEY, &enabled);
}

/// Whether Android's opt-in background relay foreground service is enabled on this device.
pub fn load_android_bg_relay_enabled() -> bool {
    storage::get::<bool>(DEVICE_ANDROID_BG_RELAY_KEY).unwrap_or(false)
}

/// Toggle Android's background relay foreground service (device-local; starts/stops JNI service).
#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
pub fn set_android_bg_relay_enabled(enabled: bool) {
    let _ = storage::set(DEVICE_ANDROID_BG_RELAY_KEY, &enabled);
    if enabled {
        crate::platform::os_notify::start_background_relay_service();
    } else {
        crate::platform::os_notify::stop_background_relay_service();
    }
}

/// Sync Android's background relay service state on boot/login/logout.
pub fn sync_android_bg_relay_service(is_authenticated: bool) {
    if is_authenticated && load_android_bg_relay_enabled() {
        crate::platform::os_notify::start_background_relay_service();
    } else {
        crate::platform::os_notify::stop_background_relay_service();
    }
}

pub fn is_notif_perm_banner_dismissed() -> bool {
    storage::get::<bool>(DEVICE_NOTIF_PERM_DISMISSED_KEY).unwrap_or(false)
}

pub fn dismiss_notif_perm_banner() {
    let _ = storage::set(DEVICE_NOTIF_PERM_DISMISSED_KEY, &true);
}

/// Load the device-local native SOCKS5/Tor proxy URL from local storage.
pub fn load_device_proxy_url() -> Option<String> {
    storage::get_string(DEVICE_PROXY_URL_KEY)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn save_device_proxy_url(proxy_url: Option<&str>) {
    match proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(spec) => {
            let _ = storage::set_string(DEVICE_PROXY_URL_KEY, spec);
        }
        None => {
            let _ = storage::delete(DEVICE_PROXY_URL_KEY);
        }
    }
}
/// Global settings state with per-field reactive lenses (`AppSettingsStoreExt`).
pub static SETTINGS: GlobalStore<AppSettings> = Global::new(AppSettings::default);
pub static SETTINGS_LOADING: GlobalSignal<bool> = Signal::global(|| false);
pub static SETTINGS_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);
/// NIP-78 load-state machine for retry gating (mirrors sidebar/reactions pattern).
pub static SETTINGS_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);
pub static PUBLISH_CLIENT_TAG_SAVE_PENDING: GlobalSignal<Option<bool>> = Signal::global(|| None);

/// Apply a full [`AppSettings`] snapshot granularly through per-field store lenses
/// so only fields whose values actually changed dirty their subscribers.
pub fn apply_settings_granular(next: &AppSettings) {
    let store = SETTINGS.resolve();
    let cur = store.peek().clone();
    if cur.theme != next.theme {
        store.theme().set(next.theme.clone());
    }
    if cur.blossom_servers != next.blossom_servers {
        store.blossom_servers().set(next.blossom_servers.clone());
    }
    if cur.sync_notifications != next.sync_notifications {
        store.sync_notifications().set(next.sync_notifications);
    }
    if cur.payment_method_preference != next.payment_method_preference {
        store
            .payment_method_preference()
            .set(next.payment_method_preference.clone());
    }
    if cur.mempool_endpoint != next.mempool_endpoint {
        store.mempool_endpoint().set(next.mempool_endpoint.clone());
    }
    if cur.publish_client_tag != next.publish_client_tag {
        store.publish_client_tag().set(next.publish_client_tag);
    }
    if cur.enable_negentropy_sync != next.enable_negentropy_sync {
        store
            .enable_negentropy_sync()
            .set(next.enable_negentropy_sync);
    }
    if cur.negentropy_sync_interval_minutes != next.negentropy_sync_interval_minutes {
        store
            .negentropy_sync_interval_minutes()
            .set(next.negentropy_sync_interval_minutes);
    }
    if cur.cashu_wallet_auto_load != next.cashu_wallet_auto_load {
        store
            .cashu_wallet_auto_load()
            .set(next.cashu_wallet_auto_load);
    }
    if cur.show_sensitive_content != next.show_sensitive_content {
        store
            .show_sensitive_content()
            .set(next.show_sensitive_content);
    }
    if cur.sensitive_content_policy != next.sensitive_content_policy {
        store
            .sensitive_content_policy()
            .set(next.sensitive_content_policy);
    }
    if cur.anti_spam_enabled != next.anti_spam_enabled {
        store.anti_spam_enabled().set(next.anti_spam_enabled);
    }
    if cur.warn_follow_reports != next.warn_follow_reports {
        store.warn_follow_reports().set(next.warn_follow_reports);
    }
    if cur.follow_report_collapse_threshold != next.follow_report_collapse_threshold {
        store
            .follow_report_collapse_threshold()
            .set(next.follow_report_collapse_threshold);
    }
    if cur.hide_replies_faster_than_secs != next.hide_replies_faster_than_secs {
        store
            .hide_replies_faster_than_secs()
            .set(next.hide_replies_faster_than_secs);
    }
    if cur.notifications != next.notifications {
        store.notifications().set(next.notifications.clone());
    }
    if cur.link_preview_policy != next.link_preview_policy {
        store.link_preview_policy().set(next.link_preview_policy);
    }
    if cur.proxy_url != next.proxy_url {
        store.proxy_url().set(next.proxy_url.clone());
        // Defense-in-depth: keep runtime HTTP + Nostr proxy mirrors synchronized
        // whenever settings hydration mutates `proxy_url`.
        if let Err(e) = crate::platform::http::set_http_proxy(next.proxy_url.as_deref()) {
            log::error!("Failed to synchronize HTTP proxy during settings apply (failing closed): {e}");
        }
        crate::stores::nostr_client::set_proxy_mirror(next.proxy_url.clone());
    }
    if cur.story_view_receipts != next.story_view_receipts {
        store.story_view_receipts().set(next.story_view_receipts);
    }
    if cur.workout_units != next.workout_units {
        store.workout_units().set(next.workout_units.clone());
    }
    if cur.locale != next.locale {
        store.locale().set(next.locale.clone());
    }
    if cur.enable_brainstorm_wot != next.enable_brainstorm_wot {
        store
            .enable_brainstorm_wot()
            .set(next.enable_brainstorm_wot);
    }
    if cur.wot_min_score != next.wot_min_score {
        store.wot_min_score().set(next.wot_min_score);
    }
    if cur.blossom_auto_mirror != next.blossom_auto_mirror {
        store.blossom_auto_mirror().set(next.blossom_auto_mirror);
    }
    if cur.blossom_read_auth_hosts != next.blossom_read_auth_hosts {
        store
            .blossom_read_auth_hosts()
            .set(next.blossom_read_auth_hosts.clone());
    }
    if cur.push != next.push {
        store.push().set(next.push.clone());
    }
    if cur.calls != next.calls {
        store.calls().set(next.calls.clone());
    }
    if cur.saved_searches != next.saved_searches {
        store.saved_searches().set(next.saved_searches.clone());
    }
    if cur.maps != next.maps {
        store.maps().set(next.maps.clone());
    }
    if cur.calendar != next.calendar {
        store.calendar().set(next.calendar.clone());
    }
    if cur.home_feed != next.home_feed {
        store.home_feed().set(next.home_feed.clone());
    }
    if cur.faith != next.faith {
        store.faith().set(next.faith.clone());
    }
    if cur.articles != next.articles {
        store.articles().set(next.articles.clone());
    }
    if cur.photos_view_mode != next.photos_view_mode {
        store.photos_view_mode().set(next.photos_view_mode);
    }
    if cur.video != next.video {
        store.video().set(next.video.clone());
    }
    if cur.payments != next.payments {
        store.payments().set(next.payments.clone());
    }
    if cur.version != next.version {
        store.version().set(next.version);
    }
}
/// Load cached settings from localStorage (synchronous)
fn load_cached_settings() -> Option<AppSettings> {
    storage::get::<AppSettings>(SETTINGS_LOCAL_STORAGE_KEY).ok()
}
/// Save settings to localStorage cache
fn cache_settings(settings: &AppSettings) {
    let _ = storage::set(SETTINGS_LOCAL_STORAGE_KEY, settings);
}

async fn drain_publish_client_tag_queue() {
    if !auth_store::is_authenticated() || *SETTINGS_LOADING.peek() {
        return;
    }

    let session_gen = auth_store::session_generation();
    *SETTINGS_LOADING.write() = true;
    *SETTINGS_ERROR.write() = None;

    loop {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let next_enabled = *PUBLISH_CLIENT_TAG_SAVE_PENDING.peek();
        let Some(next_enabled) = next_enabled else {
            break;
        };
        let settings_to_save = {
            SETTINGS.resolve().publish_client_tag().set(next_enabled);
            SETTINGS.peek().clone()
        };
        cache_settings(&settings_to_save);

        let save_res = save_settings(&settings_to_save).await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = save_res {
            log::warn!("Failed to persist client tag setting to Nostr: {}", e);
            *SETTINGS_ERROR.write() = Some(e);
            break;
        } else {
            *SETTINGS_ERROR.write() = None;
            let mut pending = PUBLISH_CLIENT_TAG_SAVE_PENDING.write();
            if pending.as_ref() == Some(&next_enabled) {
                pending.take();
            }
        }
    }

    if auth_store::session_current(session_gen) {
        *SETTINGS_LOADING.write() = false;
    }
}
fn detect_legacy_faith_traditions() -> Vec<FaithTradition> {
    let mut detected = Vec::new();
    let has_bible_favs = storage::get::<Vec<String>>("nostr_blue_bible_favorite_translations")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let has_quran_favs = storage::get::<Vec<String>>("nostr_blue_quran_favorite_editions")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if has_bible_favs {
        detected.push(FaithTradition::Bible);
    }
    if has_quran_favs {
        detected.push(FaithTradition::Quran);
    }
    detected
}

/// Synchronously initialize the device-local Tor / SOCKS5 proxy BEFORE any
/// cached preference blob is applied or any Nostr/HTTP client is created.
///
/// Performs a one-time migration from legacy `nostr_blue_settings.proxy_url`
/// into `DEVICE_PROXY_URL_KEY` so `UserPrefsBlob::apply()` (which rewrites
/// `nostr_blue_settings` from `load_device_proxy_url()`) can never wipe an
/// unmigrated proxy setting on cold boot.
pub fn init_device_proxy_from_storage() {
    let mut device_proxy = load_device_proxy_url();
    if device_proxy.is_none()
        && let Some(cached) = load_cached_settings()
        && let Some(legacy_proxy) = cached
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        save_device_proxy_url(Some(legacy_proxy));
        device_proxy = Some(legacy_proxy.to_string());
    }
    if let Err(e) = crate::platform::http::set_http_proxy(device_proxy.as_deref()) {
        log::error!("Failed to initialize HTTP proxy on boot (failing closed): {e}");
    }
    crate::stores::nostr_client::set_proxy_mirror(device_proxy.clone());
    if dioxus::core::Runtime::try_current().is_some() {
        SETTINGS.resolve().proxy_url().set(device_proxy);
    }
}

/// Initialize settings from localStorage cache (synchronous, for instant UI)
/// Call this during app init BEFORE async client initialization
pub fn init_settings_from_cache() {
    init_device_proxy_from_storage();
    let device_proxy = load_device_proxy_url();
    match load_cached_settings() {
        Some(mut cached) => {
            log::info!("Initialized settings from localStorage cache");
            if !cached.faith.configured && !cached.faith.enabled {
                let legacy = detect_legacy_faith_traditions();
                if !legacy.is_empty() {
                    cached.faith.enabled = true;
                    cached.faith.configured = true;
                    cached.faith.primary_tradition = legacy.first().copied();
                    cached.faith.traditions = legacy;
                    cache_settings(&cached);
                }
            }
            cached.proxy_url = device_proxy.clone();
            apply_settings_granular(&cached);
            if cached.theme != "system" {
                theme_store::set_theme_internal(theme_store::Theme::from_str(&cached.theme));
            }
            *SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
        }
        None => {
            log::debug!("No settings cache found or failed to parse");
            let legacy = detect_legacy_faith_traditions();
            if !legacy.is_empty() {
                let mut migrated = SETTINGS.peek().clone();
                migrated.faith.enabled = true;
                migrated.faith.configured = true;
                migrated.faith.primary_tradition = legacy.first().copied();
                migrated.faith.traditions = legacy;
                cache_settings(&migrated);
                apply_settings_granular(&migrated);
            }
            *SETTINGS_STATE.write() = Nip78LoadState::Pending;
        }
    }
}
/// Load settings from the legacy `nostr.blue/settings` event (NIP-78).
///
/// A migration fallback, not a second source: `user_prefs::migration`
/// calls it only when the unified `nostr.blue/prefs` blob was not applied,
/// so it never runs alongside the blob it would otherwise race.
pub async fn load_settings() -> Result<(), String> {
    // Defense-in-depth: never let the frozen legacy plaintext `nostr.blue/settings`
    // event overwrite settings once the authoritative encrypted `nostr.blue/prefs`
    // blob has already been loaded or published in this session.
    if matches!(
        *crate::stores::user_prefs::USER_PREFS_STATE.peek(),
        Nip78LoadState::Loaded
    ) || crate::stores::user_prefs::USER_PREFS_CREATED_AT
        .peek()
        .is_some()
    {
        log::debug!("Skipping legacy nostr.blue/settings load: unified prefs blob is authoritative");
        SETTINGS_LOADING.write().clone_from(&false);
        *SETTINGS_STATE.write() = Nip78LoadState::Loaded;
        return Ok(());
    }
    log::info!("Loading settings from Nostr (NIP-78)...");
    SETTINGS_LOADING.write().clone_from(&true);
    SETTINGS_ERROR.write().clone_from(&None);
    *SETTINGS_STATE.write() = Nip78LoadState::Loading;
    let generation = auth_store::session_generation();
    if !auth_store::is_authenticated() {
        log::info!("Not authenticated, using local settings");
        SETTINGS_LOADING.write().clone_from(&false);
        *SETTINGS_STATE.write() = Nip78LoadState::LoadedDefaults;
        drain_publish_client_tag_queue().await;
        return Ok(());
    }
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey_str = auth_store::AUTH_STATE.read()
        .pubkey
        .clone()
        .ok_or("No pubkey")?;
    let pubkey = nostr::key::PublicKey::from_bech32(&pubkey_str)
        .or_else(|_| nostr::key::PublicKey::from_hex(&pubkey_str))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(APP_DATA_KIND))
        .identifier(SETTINGS_D_TAG)
        .limit(1);
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "settings_store::load_settings",
    )
    .await;
    nostr_client::ensure_relays_ready(&client).await;
    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session, or completed after the authoritative
    // encrypted `nostr.blue/prefs` blob settled, must not overwrite newer state.
    if !auth_store::session_current(generation)
        || matches!(
            *crate::stores::user_prefs::USER_PREFS_STATE.peek(),
            Nip78LoadState::Loaded
        )
        || crate::stores::user_prefs::USER_PREFS_CREATED_AT
            .peek()
            .is_some()
    {
        log::info!("Settings load: superseded by session change or unified prefs blob, not applying");
        SETTINGS_LOADING.write().clone_from(&false);
        return Ok(());
    }
    match fetched {
        Ok(Some(event)) => {
            log::info!("Found settings event: {}", event.id);
            match serde_json::from_str::<AppSettings>(&event.content) {
                Ok(mut settings) => {
                    // Proxy configuration is strictly device-local; never let a
                    // synced NIP-78 settings event overwrite or clear it.
                    settings.proxy_url = load_device_proxy_url();
                    log::info!("Loaded settings from Nostr: {:?}", settings);
                    let theme = match settings.theme.as_str() {
                        "light" => theme_store::Theme::Light,
                        "dark" => theme_store::Theme::Dark,
                        _ => theme_store::Theme::System,
                    };
                    theme_store::set_theme_internal(theme);
                    crate::stores::ui::i18n::apply_locale_from_settings(settings.locale.as_deref());
                    if !settings.blossom_servers.is_empty() {
                        *blossom_store::BLOSSOM_SERVERS.resolve().data().write() =
                            settings.blossom_servers.clone();
                    }
                    cache_settings(&settings);
                    apply_settings_granular(&settings);
                    SETTINGS_LOADING.write().clone_from(&false);
                    *SETTINGS_STATE.write() = Nip78LoadState::Loaded;
                    drain_publish_client_tag_queue().await;
                    return Ok(());
                }
                Err(e) => {
                    log::warn!("Failed to parse settings: {}", e);
                    SETTINGS_ERROR
                        .write()
                        .clone_from(&Some(format!("Parse error: {}", e)));
                }
            }
        }
        Ok(None) => {
            log::info!("No settings found on Nostr, using defaults");
        }
        Err(e) => {
            log::warn!("Failed to fetch settings: {}", e);
            SETTINGS_ERROR
                .write()
                .clone_from(&Some(format!("Fetch error: {}", e)));
        }
    }
    // No settings event found or parse/fetch error. Distinguish "user relays
    // not applied" (Failed → eligible for retry) from "genuinely no settings"
    // (LoadedDefaults). This prevents a premature fetch against bootstrap
    // relays from permanently baking in defaults.
    *SETTINGS_STATE.write() = if !*USER_RELAYS_APPLIED.peek() {
        Nip78LoadState::Failed("User relays not applied, retry needed".into())
    } else {
        Nip78LoadState::LoadedDefaults
    };
    SETTINGS_LOADING.write().clone_from(&false);
    drain_publish_client_tag_queue().await;
    Ok(())
}
/// Save settings via the encrypted unified NIP-78 user preferences blob
/// (no plaintext kind-30078 dual-publish).
pub async fn save_settings(settings: &AppSettings) -> Result<(), String> {
    log::info!("Saving settings via encrypted NIP-78 preferences...");
    let mut settings_to_save = settings.clone();
    settings_to_save.blossom_servers = blossom_store::BLOSSOM_SERVERS.resolve().data().read().clone();
    cache_settings(&settings_to_save);
    // Write the store granularly FIRST, then sync the pubkey-scoped
    // `UserPrefsBlob` localStorage cache synchronously so an immediate reload
    // (before the 2s debounced relay publish completes) never restores a stale
    // cached blob over the user's latest edit.
    apply_settings_granular(&settings_to_save);
    crate::lifecycle::run_prefs_cache_snapshot_hooks();
    if !auth_store::is_authenticated() {
        log::info!("Not authenticated, skipping Nostr sync");
        return Ok(());
    }
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    crate::lifecycle::run_prefs_enqueue_main_hooks().await;
    Ok(())
}
/// Apply one change to the settings and save them.
///
/// Only the fields mutated by `change` dirty their subscribers via
/// [`apply_settings_granular`]. `label` names the change in the error log.
pub async fn update_and_publish(label: &str, change: impl FnOnce(&mut AppSettings)) {
    let mut settings = SETTINGS.peek().clone();
    change(&mut settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save {label}: {e}");
    }
}

/// Update theme and save to local cache + encrypted Nostr NIP-78 preferences.
pub async fn update_theme(theme: theme_store::Theme) {
    theme_store::set_theme_internal(theme);
    update_and_publish("the theme setting", |settings| {
        settings.theme = theme.as_str().to_string();
    })
    .await;
}

/// Update notification sync setting and save to Nostr
pub async fn update_notification_sync(enabled: bool) {
    update_and_publish("the notification sync setting", |settings| {
        settings.sync_notifications = enabled;
    })
    .await;
}

/// Materialize legacy inferred rails before mutating an unconfigured `PaymentPreferences`.
fn materialize_unconfigured_payment_prefs(settings: &AppSettings) -> PaymentPreferences {
    use nostrblue_protocol::wallet_keys::rail_ids;
    let mut prefs = settings.payments.clone();
    if !prefs.configured {
        if settings.cashu_wallet_auto_load {
            for id in [rail_ids::CASHU_DIRECT, rail_ids::CASHU_LIGHTNING] {
                if !prefs.enabled_rails.iter().any(|r| r == id) {
                    prefs.enabled_rails.insert(0, id.to_string());
                }
            }
        }
        if settings.payment_method_preference == "manual_only" {
            prefs
                .enabled_rails
                .retain(|r| r == rail_ids::EXTERNAL_QR || r == rail_ids::NIP_A3_PAYTO);
        }
    }
    prefs
}

/// Save the full multi-rail `PaymentPreferences` struct and keep legacy fields
/// synchronized for backward compatibility across older clients/zaps.
pub async fn update_payment_preferences(mut prefs: PaymentPreferences) {
    #[cfg(feature = "cashu")]
    use nostrblue_protocol::wallet_keys::rail_ids;
    prefs.configured = true;
    // Ensure spend_priority covers all enabled rails without duplicates.
    let mut dedup_priority = Vec::new();
    for id in &prefs.spend_priority {
        if prefs.enabled_rails.contains(id) && !dedup_priority.contains(id) {
            dedup_priority.push(id.clone());
        }
    }
    for id in &prefs.enabled_rails {
        if !dedup_priority.contains(id) {
            dedup_priority.push(id.clone());
        }
    }
    prefs.spend_priority = dedup_priority;
    let legacy_pref = prefs.derive_legacy_payment_method_preference();

    update_and_publish("payment & wallet preferences", |settings| {
        #[cfg(feature = "cashu")]
        {
            let cashu_on = prefs.enabled
                && (prefs.enabled_rails.iter().any(|r| r == rail_ids::CASHU_DIRECT)
                    || prefs
                        .enabled_rails
                        .iter()
                        .any(|r| r == rail_ids::CASHU_LIGHTNING));
            settings.cashu_wallet_auto_load = cashu_on;
        }
        settings.payment_method_preference = legacy_pref;
        settings.payments = prefs;
    })
    .await;
}

/// Toggle the master payments switch on/off without discarding the user's selected rails.
pub async fn set_payments_enabled(enabled: bool) {
    let mut prefs = materialize_unconfigured_payment_prefs(&SETTINGS.peek());
    prefs.enabled = enabled;
    update_payment_preferences(prefs).await;
}

/// Toggle an entire settlement currency (`Bitcoin` or `Scruple`) on or off while
/// preserving compiled-out rails from other platforms/builds.
pub async fn toggle_payment_asset(
    asset: nostrblue_protocol::wallet_keys::PaymentAssetKind,
    enabled: bool,
    restore_rails: Option<Vec<String>>,
) {
    let mut prefs = materialize_unconfigured_payment_prefs(&SETTINGS.peek());
    prefs.apply_asset_toggle(asset, enabled, restore_rails.as_deref());
    update_payment_preferences(prefs).await;
}

/// Save `/welcome` Step 3 payment selections without stripping compiled-out rails.
pub async fn merge_welcome_payment_selection(enabled: bool, selected_build_rails: Vec<String>) {
    let mut prefs = SETTINGS.peek().payments.clone();
    prefs.merge_welcome_selection(enabled, selected_build_rails);
    update_payment_preferences(prefs).await;
}

/// Independently enable or disable a single payment rail (users can enable 0, 1, or many).
pub async fn toggle_payment_rail(rail_id: &str, enabled: bool) {
    let mut prefs = materialize_unconfigured_payment_prefs(&SETTINGS.peek());
    if enabled {
        prefs.enabled = true;
        if !prefs.enabled_rails.iter().any(|r| r == rail_id) {
            prefs.enabled_rails.push(rail_id.to_string());
        }
        if !prefs.spend_priority.iter().any(|r| r == rail_id) {
            prefs.spend_priority.push(rail_id.to_string());
        }
    } else {
        prefs.enabled_rails.retain(|r| r != rail_id);
        prefs.spend_priority.retain(|r| r != rail_id);
    }
    update_payment_preferences(prefs).await;
}

/// Reorder an enabled rail higher or lower within its settlement asset's spend priority.
pub async fn move_payment_rail_priority(rail_id: &str, move_up: bool) {
    let mut prefs = materialize_unconfigured_payment_prefs(&SETTINGS.peek());
    prefs.move_rail_priority_within_asset(rail_id, move_up);
    update_payment_preferences(prefs).await;
}

/// Update whether checkout/zaps should always show the multi-wallet picker.
pub async fn set_payments_ask_before_paying(ask: bool) {
    let mut prefs = SETTINGS.peek().payments.clone();
    prefs.ask_before_paying = ask;
    update_payment_preferences(prefs).await;
}

/// Update preferred display currency for secondary conversions (`USD`, `EUR`, etc.).
pub async fn set_payments_display_currency(currency: String) {
    let mut prefs = SETTINGS.peek().payments.clone();
    let clean = currency.trim().to_ascii_uppercase();
    if !clean.is_empty() {
        prefs.display_currency = clean;
    }
    update_payment_preferences(prefs).await;
}

/// Toggle global wallet balance privacy masking (`••••`) synced in NIP-78 preferences.
pub async fn set_hide_wallet_balances(hide: bool) {
    let mut prefs = SETTINGS.peek().payments.clone();
    prefs.hide_wallet_balances = hide;
    update_payment_preferences(prefs).await;
}

/// Update `/wallet` default landing view (`"portfolio"` or `"last"`).
pub async fn set_wallet_hub_default_view(view: String) {
    let normalized = match view.trim() {
        "last" => "last".to_string(),
        _ => "portfolio".to_string(),
    };
    let mut prefs = SETTINGS.peek().payments.clone();
    prefs.wallet_hub_default_view = normalized;
    update_payment_preferences(prefs).await;
}

/// Toggle hiding zero-balance assets on `/wallet` Portfolio Overview.
pub async fn set_wallet_hub_hide_empty(hide_empty: bool) {
    let mut prefs = SETTINGS.peek().payments.clone();
    prefs.wallet_hub_hide_empty = hide_empty;
    update_payment_preferences(prefs).await;
}

/// Update client tag publishing setting and save to Nostr
pub async fn update_publish_client_tag(enabled: bool) {
    SETTINGS.resolve().publish_client_tag().set(enabled);
    let settings = SETTINGS.peek().clone();
    cache_settings(&settings);
    PUBLISH_CLIENT_TAG_SAVE_PENDING.write().replace(enabled);
    if !auth_store::is_authenticated() {
        return;
    }
    drain_publish_client_tag_queue().await;
}

/// Update Brainstorm Web-of-Trust enrichment enabled setting and save to Nostr.
pub async fn update_brainstorm_wot_enabled(enabled: bool) {
    update_and_publish("the Brainstorm Web-of-Trust setting", |settings| {
        settings.enable_brainstorm_wot = enabled;
    })
    .await;
}

/// Update minimum Web-of-Trust score threshold (`0..=100`) and save to Nostr.
pub async fn update_wot_min_score(score: u8) {
    let clamped = score.min(100);
    update_and_publish("the Web-of-Trust minimum score", move |settings| {
        settings.wot_min_score = clamped;
    })
    .await;
    crate::stores::social::wot_store::notify_threshold_changed();
}

/// Update negentropy sync enabled setting and save to Nostr
pub async fn update_negentropy_sync_enabled(enabled: bool) {
    update_and_publish("the negentropy sync setting", |settings| {
        settings.enable_negentropy_sync = enabled;
    })
    .await;
}

/// Update negentropy sync interval setting and save to Nostr
pub async fn update_negentropy_sync_interval_minutes(interval_minutes: u32) {
    update_and_publish("the negentropy sync interval setting", |settings| {
        settings.negentropy_sync_interval_minutes = interval_minutes.clamp(1, 1440);
    })
    .await;
}

/// Update workout units setting ("auto" | "metric" | "imperial") and save
pub async fn update_workout_units(units: String) {
    let units = match units.as_str() {
        "metric" => "metric".to_string(),
        "imperial" => "imperial".to_string(),
        _ => "auto".to_string(),
    };
    update_and_publish("the workout units setting", move |settings| {
        settings.workout_units = units;
    })
    .await;
}

/// Update display locale preference (`"auto"` or ISO-639-1 code) and save.
pub async fn update_locale(locale: Option<String>) {
    SETTINGS.resolve().locale().set(locale);
    let settings = SETTINGS.peek().clone();
    cache_settings(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save the locale setting: {e}");
    }
}

/// Validate that a mempool endpoint is a public `http(s)://` URL (blocking `javascript:` XSS & SSRF).
fn sanitize_mempool_endpoint(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || !nostrblue_protocol::validation::is_valid_http_url(trimmed)
        || crate::platform::http::validate_outbound_url(trimmed, false).is_err()
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Get current mempool endpoint (returns default if empty or invalid)
pub fn get_mempool_endpoint() -> String {
    let endpoint = SETTINGS.resolve().mempool_endpoint().read().clone();
    sanitize_mempool_endpoint(&endpoint).unwrap_or_else(default_mempool_endpoint)
}

/// Get the canonical external origin for links shared outside the app.
pub fn get_canonical_external_origin() -> String {
    #[cfg(feature = "web")]
    {
        web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .filter(|origin| !origin.is_empty())
            .unwrap_or_else(|| "https://nostr.blue".to_string())
    }
    #[cfg(not(feature = "web"))]
    {
        "https://nostr.blue".to_string()
    }
}
/// Update mempool endpoint and save to Nostr (rejecting non-HTTP/SSRF endpoints).
pub async fn update_mempool_endpoint(endpoint: String) {
    let validated = sanitize_mempool_endpoint(&endpoint).unwrap_or_else(default_mempool_endpoint);
    update_and_publish("the mempool endpoint", move |settings| {
        settings.mempool_endpoint = validated;
    })
    .await;
}
/// Reset mempool endpoint to default
pub async fn reset_mempool_endpoint() {
    update_mempool_endpoint(default_mempool_endpoint()).await;
}

/// Update 3-state NIP-36 sensitive content policy (`Blur`, `Show`, `Hide`)
/// while keeping legacy `show_sensitive_content` in sync.
pub async fn update_sensitive_content_policy(policy: SensitiveContentPolicy) {
    update_and_publish("the sensitive-content policy", |settings| {
        settings.sensitive_content_policy = Some(policy);
        settings.show_sensitive_content = policy == SensitiveContentPolicy::Show;
    })
    .await;
}

/// Update client-side untrusted anti-spam filtering toggle.
pub async fn update_anti_spam_enabled(enabled: bool) {
    update_and_publish("the anti-spam filtering setting", |settings| {
        settings.anti_spam_enabled = enabled;
    })
    .await;
}

/// Update follow-authored NIP-56 report warning banner visibility.
pub async fn update_warn_follow_reports(enabled: bool) {
    update_and_publish("the follow-report warning setting", |settings| {
        settings.warn_follow_reports = enabled;
    })
    .await;
}

/// Update follow-authored NIP-56 report auto-collapse threshold (`0` = banner only).
pub async fn update_follow_report_collapse_threshold(threshold: u8) {
    update_and_publish("the follow-report auto-collapse threshold", |settings| {
        settings.follow_report_collapse_threshold = threshold.min(20);
    })
    .await;
}

/// Update BUD-11 `401` read-auth explicitly consented host list.
pub async fn update_blossom_read_auth_hosts(hosts: Vec<String>) {
    let mut normalized: Vec<String> = hosts
        .into_iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty() && !h.contains('/') && !h.contains(':'))
        .collect();
    normalized.sort_unstable();
    normalized.dedup();
    update_and_publish("Blossom read-auth host permissions", |settings| {
        settings.blossom_read_auth_hosts = normalized;
    })
    .await;
}

/// Update encrypted push notification preferences.
pub async fn update_push_preferences(change: impl FnOnce(&mut PushPreferences)) {
    update_and_publish("push notification settings", |settings| {
        change(&mut settings.push);
    })
    .await;
}

/// Update encrypted WebRTC calling preferences (NIP-AC).
pub async fn update_call_preferences(change: impl FnOnce(&mut CallPreferences)) {
    update_and_publish("call settings", |settings| {
        change(&mut settings.calls);
        settings.calls.custom_ice_servers.retain(|srv| {
            srv.urls.iter().any(|u| {
                let lower = u.trim().to_ascii_lowercase();
                lower.starts_with("stun:")
                    || lower.starts_with("stuns:")
                    || lower.starts_with("turn:")
                    || lower.starts_with("turns:")
            })
        });
        settings.calls.custom_ice_servers.truncate(12);
    })
    .await;
}

/// Update saved search queries (bounded to 32 unique queries).
pub async fn update_saved_searches(mut saved: Vec<SavedSearchPref>) {
    saved.retain(|s| !s.query.trim().is_empty());
    saved.truncate(32);
    update_and_publish("saved searches", |settings| {
        settings.saved_searches = saved;
    })
    .await;
}

/// Update optional bot fast-reply filter threshold in seconds (`0` = disabled).
pub async fn update_hide_replies_faster_than_secs(secs: u16) {
    update_and_publish("the fast-reply bot filter", |settings| {
        settings.hide_replies_faster_than_secs = secs.min(300);
    })
    .await;
}

/// Update notification feed & OS alert preferences (optimistic local cache + encrypted NIP-78 sync).
pub async fn update_notification_prefs(change: impl FnOnce(&mut NotificationPreferences)) {
    let mut next = SETTINGS.peek().clone();
    change(&mut next.notifications);
    next.notifications.quiet_hours_start %= 24;
    next.notifications.quiet_hours_end %= 24;
    cache_settings(&next);
    apply_settings_granular(&next);
    if let Err(err) = save_settings(&next).await {
        log::warn!("Notification preference sync failed: {err}");
    }
}

pub async fn update_story_view_receipts(enabled: bool) {
    update_and_publish("the story view-receipt setting", |settings| {
        settings.story_view_receipts = enabled;
    })
    .await;
}

pub async fn update_photos_view_mode(mode: PhotosViewMode) {
    update_and_publish("the photos view mode", |settings| {
        settings.photos_view_mode = mode;
    })
    .await;
}

/// Update `/videos` and `/videos/verts` playback preferences (local cache + encrypted NIP-78 sync).
pub async fn update_video_settings(change: impl FnOnce(&mut VideoSettings)) {
    let mut next = SETTINGS.peek().clone();
    change(&mut next.video);
    cache_settings(&next);
    apply_settings_granular(&next);
    if let Err(err) = save_settings(&next).await {
        log::warn!("Video preference sync failed: {err}");
    }
}

pub async fn update_blossom_auto_mirror(enabled: bool) {
    update_and_publish("the Blossom auto-mirror setting", |settings| {
        settings.blossom_auto_mirror = enabled;
    })
    .await;
}

pub async fn update_maps(change: impl FnOnce(&mut crate::stores::map_store::MapSettings)) {
    let mut next = SETTINGS.peek().clone();
    change(&mut next.maps);
    cache_settings(&next);
    apply_settings_granular(&next);
    if let Err(err) = save_settings(&next).await {
        log::warn!("Map preference sync failed: {err}");
    }
}

pub async fn update_calendar_settings(change: impl FnOnce(&mut CalendarSettings)) {
    let mut next = SETTINGS.peek().clone();
    change(&mut next.calendar);
    cache_settings(&next);
    apply_settings_granular(&next);
    if let Err(err) = save_settings(&next).await {
        log::warn!("Calendar preference sync failed: {err}");
    }
}

/// Update Home feed content-type toggles or custom feeds, persisting immediately
/// to local cache (even for guests) and syncing via encrypted NIP-78 `UserPrefsBlob`.
pub async fn update_home_feed_settings(
    change: impl FnOnce(&mut crate::feed_definition::HomeFeedSettings),
) {
    let mut next = SETTINGS.peek().clone();
    change(&mut next.home_feed);
    next.home_feed.content_types.ensure_non_empty();
    cache_settings(&next);
    apply_settings_granular(&next);
    if let Err(err) = save_settings(&next).await {
        log::warn!("Home feed preference sync failed: {err}");
    }
}

/// Update unified `/faith` settings, persisting immediately to local cache (even
/// for guests) and enqueueing encrypted NIP-78 sync when signed in.
#[cfg_attr(not(feature = "scripture"), allow(dead_code))]
pub async fn update_faith_settings(mut faith: FaithSettings) {
    faith.configured = true;
    // Deduplicate traditions while preserving order.
    let mut deduped = Vec::new();
    for t in faith.traditions {
        if !deduped.contains(&t) {
            deduped.push(t);
        }
    }
    faith.traditions = deduped;
    if faith.traditions.is_empty() {
        faith.enabled = false;
    }
    if let Some(primary) = faith.primary_tradition
        && !faith.traditions.contains(&primary)
    {
        faith.primary_tradition = faith.traditions.first().copied();
    }
    let mut settings = SETTINGS.peek().clone();
    settings.faith = faith;
    cache_settings(&settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save the Faith settings: {e}");
    }
}

/// Update `/articles` reading display & hub preferences (optimistic local save + debounced NIP-78 sync).
pub async fn update_article_reader_prefs(articles: ArticleReaderPrefs) {
    let mut settings = SETTINGS.peek().clone();
    settings.articles = articles;
    cache_settings(&settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save Article reader preferences: {e}");
    }
}

/// Update only the reader typography/display preferences inside `/faith`.
#[cfg_attr(not(feature = "scripture"), allow(dead_code))]
pub async fn update_faith_reader_prefs(reader: FaithReaderPrefs) {
    let mut settings = SETTINGS.peek().clone();
    settings.faith.reader = reader;
    cache_settings(&settings);
    apply_settings_granular(&settings);
    if let Err(e) = save_settings(&settings).await {
        log::error!("Failed to save Faith reader preferences: {e}");
    }
}

/// Enable `/faith` with the given tradition(s) in one call (used by Welcome &
/// quick-enable banners).
#[cfg_attr(not(feature = "scripture"), allow(dead_code))]
pub async fn enable_faith_with_traditions(traditions: Vec<FaithTradition>) {
    let mut faith = SETTINGS.peek().faith.clone();
    let list = if traditions.is_empty() {
        vec![FaithTradition::Bible]
    } else {
        traditions
    };
    faith.enabled = true;
    faith.configured = true;
    faith.primary_tradition = list.first().copied();
    faith.traditions = list;
    update_faith_settings(faith).await;
}

/// Update link-preview auto-fetch privacy policy (Never / FollowsOnly / Always).
pub async fn update_link_preview_policy(policy: LinkPreviewPolicy) {
    update_and_publish("the link-preview privacy policy", |settings| {
        settings.link_preview_policy = policy;
    })
    .await;
}

/// Return the configured native SOCKS5/Tor proxy URL (untracked peek).
#[cfg(not(target_arch = "wasm32"))]
pub fn get_proxy_url() -> Option<String> {
    SETTINGS
        .peek()
        .proxy_url
        .as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(load_device_proxy_url)
}

/// Update the device-local native SOCKS5/Tor proxy URL, applying it to HTTP
/// clients, the Nostr relay pool, NWC, NIP-46 remote signers, and Cashu mints.
/// Pass `None` or an empty string to disable. Never published to Nostr relays.
pub async fn update_proxy_url(proxy_url: Option<String>) -> Result<(), String> {
    let cleaned = proxy_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(ref spec) = cleaned
        && crate::stores::nostr_client::parse_proxy_config(spec).is_none()
    {
        return Err(
            "Invalid proxy address. Use host:port, socks5h://127.0.0.1:9050, or onion://127.0.0.1:9050."
                .to_string(),
        );
    }
    crate::platform::http::set_http_proxy(cleaned.as_deref())?;
    crate::stores::nostr_client::set_proxy_mirror(cleaned.clone());
    save_device_proxy_url(cleaned.as_deref());
    SETTINGS.resolve().proxy_url().set(cleaned);
    // Rebuild NIP-46 remote signer FIRST (shutting down the old unproxied
    // bunker fail-closed) so `apply_proxy_change()` performs a single client
    // rebuild with the new proxied signer while preserving all user NIP-65,
    // DM, local, and indexer relays.
    if let Err(e) = crate::stores::auth_store::reapply_proxy_to_remote_signer().await {
        log::warn!("Failed to reapply proxy to NIP-46 remote signer (detached fail-closed): {e}");
    }
    let relay_result = crate::stores::nostr_client::apply_proxy_change().await;
    let nwc_result = crate::stores::nwc_store::reapply_proxy().await;
    if let Err(ref e) = nwc_result {
        log::warn!(
            "Failed to reapply proxy to NWC wallet transport (disconnected fail-closed): {e}"
        );
    }
    crate::lifecycle::run_proxy_change_hooks().await;
    relay_result?;
    nwc_result
}

#[cfg(test)]
mod tests {
    use super::AppSettings;

    #[test]
    fn publish_client_tag_defaults_to_true_when_missing() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"system","version":5}"#).expect("valid settings");
        assert!(settings.publish_client_tag);
    }

    #[test]
    fn negentropy_sync_defaults_when_missing() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"system","version":6}"#).expect("valid settings");
        assert!(settings.enable_negentropy_sync);
        assert_eq!(settings.negentropy_sync_interval_minutes, 5);
    }

    #[test]
    fn locale_defaults_to_none_on_legacy_v7_blob() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"theme":"dark","version":7}"#).expect("valid v7 settings");
        assert_eq!(settings.locale, None);
        let with_locale: AppSettings = serde_json::from_str(
            r#"{"theme":"dark","locale":"es","version":7}"#,
        )
        .expect("valid v7 settings with locale");
        assert_eq!(with_locale.locale.as_deref(), Some("es"));
        assert!(with_locale.enable_brainstorm_wot);
        assert!(!with_locale.faith.enabled);
        assert_eq!(with_locale.faith.traditions, vec![super::FaithTradition::Bible]);
        assert!(with_locale.home_feed.content_types.is_default());
        assert!(with_locale.home_feed.custom_feeds.is_empty());
    }

    #[test]
    fn faith_settings_helpers_distinguish_single_and_multi_traditions() {
        use super::{FaithSettings, FaithTradition};
        let bible_only = FaithSettings {
            enabled: true,
            configured: true,
            traditions: vec![FaithTradition::Bible],
            ..Default::default()
        };
        assert!(bible_only.is_active());
        assert!(bible_only.is_bible_only());
        assert!(!bible_only.is_quran_only());
        assert!(!bible_only.has_both());
        assert_eq!(bible_only.effective_primary(), FaithTradition::Bible);

        let quran_only = FaithSettings {
            enabled: true,
            configured: true,
            traditions: vec![FaithTradition::Quran],
            ..Default::default()
        };
        assert!(quran_only.is_quran_only());
        assert_eq!(quran_only.effective_primary(), FaithTradition::Quran);

        let both = FaithSettings {
            enabled: true,
            configured: true,
            traditions: vec![FaithTradition::Bible, FaithTradition::Quran],
            primary_tradition: Some(FaithTradition::Quran),
            ..Default::default()
        };
        assert!(both.has_both());
        assert!(!both.is_bible_only());
        assert!(!both.is_quran_only());
        assert_eq!(both.effective_primary(), FaithTradition::Quran);
    }

    #[tokio::test]
    async fn legacy_load_settings_skips_when_unified_prefs_blob_is_loaded() {
        use dioxus::prelude::*;
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let mut next = super::SETTINGS.peek().clone();
            next.faith.enabled = true;
            next.faith.configured = true;
            next.faith.traditions = vec![super::FaithTradition::Quran];
            super::apply_settings_granular(&next);
            *crate::stores::user_prefs::USER_PREFS_STATE.write() =
                crate::stores::ui::sidebar_store::Nip78LoadState::Loaded;
        });
        let res = super::load_settings().await;
        assert!(res.is_ok());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let faith = super::SETTINGS.peek().faith.clone();
            assert!(faith.enabled, "legacy load_settings must not clear Faith selection");
            assert_eq!(faith.traditions, vec![super::FaithTradition::Quran]);
        });
    }

    #[test]
    fn payment_asset_filtering_excludes_cross_asset_rails() {
        use super::PaymentPreferences;
        use nostrblue_protocol::wallet_keys::{rail_ids, PaymentAssetKind};

        let settings = AppSettings {
            payments: PaymentPreferences {
                enabled: true,
                configured: true,
                enabled_rails: vec![
                    rail_ids::SCRUPLE_ECASH.to_string(),
                    rail_ids::NWC.to_string(),
                    rail_ids::EXTERNAL_QR.to_string(),
                    rail_ids::NIP_A3_PAYTO.to_string(),
                ],
                spend_priority: vec![
                    rail_ids::SCRUPLE_ECASH.to_string(),
                    rail_ids::NWC.to_string(),
                    rail_ids::EXTERNAL_QR.to_string(),
                    rail_ids::NIP_A3_PAYTO.to_string(),
                ],
                ask_before_paying: false,
                display_currency: "USD".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };

        let btc = settings
            .payments
            .effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);
        assert_eq!(
            btc,
            vec![rail_ids::NWC.to_string(), rail_ids::EXTERNAL_QR.to_string()]
        );
        assert!(!btc.iter().any(|r| r == rail_ids::SCRUPLE_ECASH));
        assert!(!btc.iter().any(|r| r == rail_ids::NIP_A3_PAYTO));
        assert!(settings
            .payments
            .is_asset_enabled(PaymentAssetKind::BtcSats, &settings));
        assert_eq!(
            settings.payments.is_asset_enabled(PaymentAssetKind::ScrupleGrains, &settings),
            cfg!(feature = "scruple")
        );
        // WebLN is strictly web-only.
        assert_eq!(
            PaymentPreferences::is_rail_supported_in_build(rail_ids::WEBLN),
            cfg!(feature = "web")
        );
    }

    #[test]
    fn move_rail_priority_swaps_strictly_within_same_asset_and_skips_hidden_rails() {
        use super::PaymentPreferences;
        use nostrblue_protocol::wallet_keys::{rail_ids, PaymentAssetKind};

        // Interleave a non-BTC rail (and possibly compiled-out rails) between NWC and EXTERNAL_QR.
        let mut prefs = PaymentPreferences {
            enabled: true,
            configured: true,
            enabled_rails: vec![
                rail_ids::NWC.to_string(),
                rail_ids::SCRUPLE_ECASH.to_string(),
                "future_btc_rail".to_string(),
                rail_ids::EXTERNAL_QR.to_string(),
            ],
            spend_priority: vec![
                rail_ids::NWC.to_string(),
                rail_ids::SCRUPLE_ECASH.to_string(),
                "future_btc_rail".to_string(),
                rail_ids::EXTERNAL_QR.to_string(),
            ],
            ask_before_paying: false,
            display_currency: "USD".to_string(),
            ..Default::default()
        };

        // Single move-up on EXTERNAL_QR must immediately jump ahead of NWC in BTC order,
        // without needing multiple clicks past hidden or other-asset rails.
        prefs.move_rail_priority_within_asset(rail_ids::EXTERNAL_QR, true);
        let settings = AppSettings {
            payments: prefs.clone(),
            ..Default::default()
        };
        let btc = prefs.effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings);
        assert_eq!(
            btc,
            vec![rail_ids::EXTERNAL_QR.to_string(), rail_ids::NWC.to_string()]
        );
        // Unknown & other-asset rails remain preserved in spend_priority.
        assert!(prefs.spend_priority.iter().any(|r| r == "future_btc_rail"));
        assert!(prefs
            .spend_priority
            .iter()
            .any(|r| r == rail_ids::SCRUPLE_ECASH));
    }

    #[test]
    fn toggle_asset_and_welcome_merge_preserve_compiled_out_rails() {
        use super::PaymentPreferences;
        use nostrblue_protocol::wallet_keys::{rail_ids, PaymentAssetKind};

        let mut prefs = PaymentPreferences {
            enabled: true,
            configured: true,
            enabled_rails: vec![
                rail_ids::NWC.to_string(),
                rail_ids::EXTERNAL_QR.to_string(),
                "future_cross_device_rail".to_string(),
                rail_ids::CASHU_DIRECT.to_string(),
            ],
            spend_priority: vec![
                rail_ids::NWC.to_string(),
                rail_ids::EXTERNAL_QR.to_string(),
                "future_cross_device_rail".to_string(),
                rail_ids::CASHU_DIRECT.to_string(),
            ],
            ask_before_paying: false,
            display_currency: "USD".to_string(),
            ..Default::default()
        };

        prefs.apply_asset_toggle(PaymentAssetKind::BtcSats, false, None);
        assert!(!prefs.enabled_rails.iter().any(|r| r == rail_ids::NWC));
        assert!(!prefs
            .enabled_rails
            .iter()
            .any(|r| r == rail_ids::EXTERNAL_QR));
        assert!(prefs
            .enabled_rails
            .iter()
            .any(|r| r == "future_cross_device_rail"));
        if !cfg!(feature = "cashu") {
            assert!(
                prefs.enabled_rails.iter().any(|r| r == rail_ids::CASHU_DIRECT),
                "non-cashu / playstore build must preserve Cashu preference when toggling Bitcoin off"
            );
        }

        // Welcome merge also preserves compiled-out rails.
        prefs.merge_welcome_selection(true, vec![rail_ids::NWC.to_string()]);
        assert!(prefs.enabled_rails.iter().any(|r| r == rail_ids::NWC));
        assert!(prefs
            .enabled_rails
            .iter()
            .any(|r| r == "future_cross_device_rail"));
        if !cfg!(feature = "cashu") {
            assert!(prefs.enabled_rails.iter().any(|r| r == rail_ids::CASHU_DIRECT));
        }
    }

    #[test]
    fn legacy_payment_preference_uses_first_btc_rail_not_scruple() {
        use super::PaymentPreferences;
        use nostrblue_protocol::wallet_keys::rail_ids;

        let prefs = PaymentPreferences {
            enabled: true,
            configured: true,
            enabled_rails: vec![
                rail_ids::SCRUPLE_ECASH.to_string(),
                rail_ids::CASHU_DIRECT.to_string(),
                rail_ids::NWC.to_string(),
            ],
            spend_priority: vec![
                rail_ids::SCRUPLE_ECASH.to_string(),
                rail_ids::CASHU_DIRECT.to_string(),
                rail_ids::NWC.to_string(),
            ],
            ask_before_paying: false,
            display_currency: "USD".to_string(),
            ..Default::default()
        };
        assert_eq!(prefs.derive_legacy_payment_method_preference(), "cashu_first");
    }

    #[cfg(feature = "native")]
    #[test]
    fn init_device_proxy_restores_and_migrates_legacy_proxy_url() {
        let _ = crate::platform::storage::delete(super::DEVICE_PROXY_URL_KEY);
        let legacy = super::AppSettings {
            proxy_url: Some("socks5h://127.0.0.1:9050".to_string()),
            ..Default::default()
        };
        let _ = crate::platform::storage::set(super::SETTINGS_LOCAL_STORAGE_KEY, &legacy);

        super::init_device_proxy_from_storage();

        assert_eq!(
            super::load_device_proxy_url().as_deref(),
            Some("socks5h://127.0.0.1:9050"),
            "legacy proxy_url must be migrated into DEVICE_PROXY_URL_KEY before prefs hydration"
        );
        #[cfg(not(target_arch = "wasm32"))]
        assert!(
            crate::stores::nostr_client::is_native_proxy_configured(),
            "nostr_client proxy mirror must be primed synchronously on cold boot"
        );

        // Cleanup shared storage state for subsequent tests.
        let _ = crate::platform::storage::delete(super::DEVICE_PROXY_URL_KEY);
        let _ = crate::platform::storage::delete(super::SETTINGS_LOCAL_STORAGE_KEY);
        let _ = crate::platform::http::set_http_proxy(None);
        crate::stores::nostr_client::set_proxy_mirror(None);
    }

    #[test]
    fn video_settings_defaults_and_backwards_compat_deserialization() {
        let def = super::VideoSettings::default();
        assert!(def.verts_unseen_first);
        assert_eq!(def.verts_prefetch_mode, super::VertsPrefetchMode::Auto);
        assert_eq!(def.verts_playback_speed_pct, 100);
        assert!((def.verts_playback_rate() - 1.0).abs() < f64::EPSILON);
        assert!(!def.verts_show_top_comment);

        // Legacy NIP-78 blob missing the new fields must preserve defaults.
        let legacy: super::VideoSettings =
            serde_json::from_str(r#"{"verts_muted":true,"verts_auto_advance":true}"#)
                .expect("legacy VideoSettings deserializes cleanly");
        assert!(legacy.verts_muted);
        assert!(legacy.verts_auto_advance);
        assert!(legacy.verts_unseen_first);
        assert_eq!(legacy.verts_prefetch_mode, super::VertsPrefetchMode::Auto);
        assert_eq!(legacy.verts_playback_speed_pct, 100);
        assert!(!legacy.verts_show_top_comment);

        // Discrete speed clamping snaps cleanly to supported presets.
        let fast = super::VideoSettings {
            verts_playback_speed_pct: 150,
            ..Default::default()
        };
        assert!((fast.verts_playback_rate() - 1.5).abs() < f64::EPSILON);
    }
}
