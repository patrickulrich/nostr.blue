//! Shared responsive Settings Workbench Shell (`SettingsShell`).
//!
//! - **Desktop (`>= 1024px`)**: 2-column Master-Detail workbench (`max-w-5xl`)
//!   with a `52px` frosted header (live word-prefix search + encrypted NIP-78
//!   sync status pill), sticky left category rail (`w-[248px]`) with live status
//!   badges, and right detail canvas (`max-w-3xl`).
//! - **Mobile / Tablet (`< 1024px`)**: Unified `52px` `SettingsPageHeader`
//!   (root drawer trigger or back arrow) + focused single-column detail view.
//! - **Single-mount guarantee**: `children` is mounted ONCE across breakpoints
//!   so nested effects, forms, and subscriptions never double-mount.

use super::catalog::{
    build_settings_catalog, filter_settings_catalog, SettingsCatalogItem, SettingsCategory,
};
use crate::components::icons::{
    BellIcon, ChevronRightAltIcon, CpuIcon, RadioIcon, SearchIcon, SettingsIcon, ShieldIcon,
    SparklesIcon, SunIcon, UserIcon, WalletIcon, XIcon,
};
use crate::components::{
    SettingsPageHeader, SettingsStatusPill, SettingsTone, UserAvatar,
};
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, profiles, relay, settings_store};
use crate::utils::format::{format_npub_short, truncate_pubkey};
use dioxus::prelude::*;

pub(super) fn render_category_icon(category: SettingsCategory, class: &str) -> Element {
    let cls = class.to_string();
    match category {
        SettingsCategory::Account => rsx! { UserIcon { class: cls } },
        SettingsCategory::Appearance => rsx! { SunIcon { class: cls } },
        SettingsCategory::Notifications => rsx! { BellIcon { class: cls } },
        SettingsCategory::Payments => rsx! { WalletIcon { class: cls } },
        SettingsCategory::TrustSafety => rsx! { ShieldIcon { class: cls } },
        SettingsCategory::RelaysPrivacy => rsx! { RadioIcon { class: cls } },
        SettingsCategory::Apps => rsx! { SparklesIcon { class: cls } },
        SettingsCategory::System => rsx! { CpuIcon { class: cls } },
    }
}

/// Compact encrypted NIP-78 sync status pill shown in Settings headers.
#[component]
pub fn SettingsSyncBadge() -> Element {
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    if !is_auth {
        return rsx! {
            SettingsStatusPill {
                label: "Local".to_string(),
                tone: SettingsTone::Neutral,
            }
        };
    }
    if *settings_store::SETTINGS_LOADING.read() {
        return rsx! {
            SettingsStatusPill {
                label: tr("settings.syncing"),
                tone: SettingsTone::Primary,
            }
        };
    }
    if let Some(err) = settings_store::SETTINGS_ERROR.read().as_ref() {
        return rsx! {
            span { title: "{err}",
                SettingsStatusPill {
                    label: tr("settings.sync_failed"),
                    tone: SettingsTone::Destructive,
                }
            }
        };
    }
    rsx! {
        SettingsStatusPill {
            label: tr("settings.synced_nip78"),
            tone: SettingsTone::Emerald,
        }
    }
}

fn format_payments_category_badge(
    enabled: bool,
    btc_n: usize,
    bch_n: usize,
    xsl_n: usize,
) -> (String, SettingsTone) {
    if !enabled {
        return ("Off".to_string(), SettingsTone::Neutral);
    }
    let mut active: Vec<(&'static str, usize)> = Vec::new();
    if btc_n > 0 {
        active.push(("BTC", btc_n));
    }
    if bch_n > 0 {
        active.push(("BCH", bch_n));
    }
    if xsl_n > 0 {
        active.push(("XSL", xsl_n));
    }
    match active.as_slice() {
        [] => ("0 active".to_string(), SettingsTone::Neutral),
        [(ticker, count)] => (format!("{ticker} · {count}"), SettingsTone::Amber),
        many => {
            let joined = many
                .iter()
                .map(|(ticker, _)| *ticker)
                .collect::<Vec<_>>()
                .join(" + ");
            (joined, SettingsTone::Amber)
        }
    }
}

fn settings_search_empty_hint() -> &'static str {
    if cfg!(feature = "cashu") {
        "Try searching by feature name or NIP number (e.g., \"quiet hours\", \"nip-42\", \"tor\", \"wot\", \"cashu\", \"blossom\")."
    } else {
        "Try searching by feature name or NIP number (e.g., \"quiet hours\", \"nip-42\", \"tor\", \"wot\", \"nwc\", \"blossom\")."
    }
}

fn localized_category_short_title(category: SettingsCategory) -> String {
    match category {
        SettingsCategory::Account => tr("settings.account"),
        SettingsCategory::Notifications => tr("settings.notifications"),
        SettingsCategory::Payments => tr("settings.payments"),
        _ => category.short_title().to_string(),
    }
}

/// Compute a short live status badge for a category tile/rail item.
pub(super) fn live_category_badge(category: SettingsCategory) -> Option<(String, SettingsTone)> {
    let settings = settings_store::SETTINGS.read().clone();
    match category {
        SettingsCategory::Account => {
            let count = crate::stores::account_roster::load_roster().len();
            if count > 1 {
                Some((format!("{count} accts"), SettingsTone::Neutral))
            } else {
                None
            }
        }
        SettingsCategory::Appearance => {
            let label = match *crate::stores::theme_store::THEME.read() {
                crate::stores::theme_store::Theme::Light => tr("settings.theme_light"),
                crate::stores::theme_store::Theme::Dark => tr("settings.theme_dark"),
                crate::stores::theme_store::Theme::System => tr("settings.units_auto"),
            };
            Some((label, SettingsTone::Neutral))
        }
        SettingsCategory::Notifications => {
            let os_on = settings_store::load_device_os_alerts_enabled();
            if os_on {
                Some(("Alerts on".to_string(), SettingsTone::Emerald))
            } else {
                Some(("Alerts off".to_string(), SettingsTone::Neutral))
            }
        }
        SettingsCategory::Payments => {
            use nostrblue_protocol::wallet_keys::PaymentAssetKind;
            let btc_n = settings
                .payments
                .effective_ordered_rails_for_asset(PaymentAssetKind::BtcSats, &settings)
                .len();
            let bch_n = if cfg!(feature = "bch") {
                settings
                    .payments
                    .effective_ordered_rails_for_asset(PaymentAssetKind::BchSats, &settings)
                    .len()
            } else {
                0
            };
            let xsl_n = if cfg!(feature = "scruple") {
                settings
                    .payments
                    .effective_ordered_rails_for_asset(PaymentAssetKind::ScrupleGrains, &settings)
                    .len()
            } else {
                0
            };
            Some(format_payments_category_badge(
                settings.payments.enabled,
                btc_n,
                bch_n,
                xsl_n,
            ))
        }
        SettingsCategory::TrustSafety => {
            let min = settings.wot_min_score;
            if wot_store::is_wot_active() {
                Some((format!("WoT ≥ {min}"), SettingsTone::Emerald))
            } else {
                Some(("Setup".to_string(), SettingsTone::Neutral))
            }
        }
        SettingsCategory::RelaysPrivacy => {
            let n = relay::USER_RELAY_METADATA
                .read()
                .as_ref()
                .map(|m| m.relays.len())
                .unwrap_or(0);
            if n > 0 {
                Some((format!("{n} relays"), SettingsTone::Cyan))
            } else {
                None
            }
        }
        SettingsCategory::Apps => None,
        SettingsCategory::System => {
            if settings.enable_negentropy_sync {
                Some(("Sync on".to_string(), SettingsTone::Emerald))
            } else {
                None
            }
        }
    }
}

/// Shared Settings search results pane (used by both Desktop workbench and Mobile hub).
#[component]
pub fn SettingsSearchResults(
    query: String,
    items: Vec<SettingsCatalogItem>,
    on_clear: EventHandler<()>,
) -> Element {
    let is_auth = auth_store::AUTH_STATE.read().is_authenticated;
    if items.is_empty() {
        return rsx! {
            div { class: "rounded-2xl border border-border/70 bg-card p-8 text-center space-y-4",
                div { class: "w-12 h-12 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                    SearchIcon { class: "w-5 h-5".to_string() }
                }
                div { class: "space-y-1",
                    h3 { class: "text-base font-semibold text-foreground",
                        "No settings match \"{query}\""
                    }
                    p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                        "{settings_search_empty_hint()}"
                    }
                }
                div { class: "flex items-center justify-center gap-2 flex-wrap pt-1",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                        onclick: move |_| on_clear.call(()),
                        "Clear search"
                    }
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            let q_for_ai = query.clone();
                            let all_items = build_settings_catalog();
                            let grounding = super::catalog::ai_grounding_summary(&all_items);
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| {
                                        use crate::stores::ai_chat_seed_store::{
                                            open_quick_ai, AiContextKind, AiContextPayload,
                                            AiQuickPrompt,
                                        };
                                        open_quick_ai(AiContextPayload {
                                            kind: AiContextKind::Custom,
                                            title: "Settings Assistant".to_string(),
                                            subtitle: Some("nostr.blue Settings".to_string()),
                                            excerpt: format!("Searching settings for: {q_for_ai}"),
                                            system_context: grounding.clone(),
                                            source_route: Some(Route::Settings {}),
                                            suggested_prompts: vec![
                                                AiQuickPrompt::new(
                                                    "Where is this setting?",
                                                    format!("Where can I configure \"{q_for_ai}\" in nostr.blue settings?"),
                                                ),
                                                AiQuickPrompt::new(
                                                    "Recommended privacy setup",
                                                    "What privacy and Web of Trust settings do you recommend in nostr.blue?",
                                                ),
                                            ],
                                            auto_prompt: Some(format!(
                                                "How do I configure \"{q_for_ai}\" in nostr.blue settings?"
                                            )),
                                        });
                                    },
                                    SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Ask AI about \"{query}\""
                                }
                            }
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }
                }
            }
        };
    }

    rsx! {
        div { class: "space-y-2.5",
            div { class: "flex items-center justify-between px-1 text-xs text-muted-foreground",
                span {
                    "{items.len()} "
                    if items.len() == 1 { "setting" } else { "settings" }
                    " matching \"{query}\""
                }
                button {
                    r#type: "button",
                    class: "text-blue-600 dark:text-blue-400 hover:underline font-medium cursor-pointer",
                    onclick: move |_| on_clear.call(()),
                    "Clear"
                }
            }
            div { class: "rounded-2xl border border-border/70 bg-card divide-y divide-border/60 overflow-hidden shadow-xs",
                for item in items {
                    {
                        let locked = item.requires_auth && !is_auth;
                        let cat_title = item.category.short_title();
                        let cat_tone = item.category.tone();
                        rsx! {
                            Link {
                                key: "{item.id}",
                                to: item.route.clone(),
                                onclick: move |_| on_clear.call(()),
                                class: "flex items-center justify-between gap-3 px-4 py-3.5 hover:bg-accent/55 transition group",
                                div { class: "flex items-center gap-3 min-w-0 flex-1",
                                    div { class: "w-9 h-9 rounded-xl border flex items-center justify-center shrink-0 {cat_tone.icon_box_class()}",
                                        {render_category_icon(item.category, "w-4 h-4")}
                                    }
                                    div { class: "min-w-0 flex-1",
                                        div { class: "flex items-center gap-2 flex-wrap",
                                            span { class: "text-sm font-medium text-foreground group-hover:text-blue-500 transition truncate",
                                                "{item.title}"
                                            }
                                            span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-medium",
                                                "{cat_title}"
                                            }
                                            if locked {
                                                span { class: "px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 text-[10px] font-medium",
                                                    "{tr(\"common.sign_in\")}"
                                                }
                                            }
                                        }
                                        p { class: "text-xs text-muted-foreground truncate mt-0.5",
                                            "{item.subtitle}"
                                        }
                                    }
                                }
                                ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground group-hover:text-foreground shrink-0 transition".to_string() }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Shared Settings Master-Detail shell used by `/settings` and all Settings sub-pages.
#[component]
pub fn SettingsShell(
    active_category: SettingsCategory,
    page_title: String,
    #[props(default)] page_subtitle: Option<String>,
    #[props(default = false)] is_hub_root: bool,
    #[props(default)] back_to: Option<Route>,
    #[props(default)] header_right: Option<Element>,
    #[props(default = false)] wide_content: bool,
    children: Element,
) -> Element {
    let mut search_query = use_signal(String::new);

    let auth = auth_store::AUTH_STATE.read();
    let my_pk = auth.pubkey.clone().unwrap_or_default();
    let my_meta = if my_pk.is_empty() {
        None
    } else {
        profiles::get_profile_tracked(&my_pk)
    };
    let display_name = my_meta
        .as_ref()
        .and_then(|m| {
            m.display_name
                .as_deref()
                .or(m.name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            if my_pk.is_empty() {
                "Guest".to_string()
            } else {
                truncate_pubkey(&my_pk)
            }
        });
    let avatar_pic = my_meta.as_ref().and_then(|m| m.picture.clone());
    let npub_short = auth_store::export_npub()
        .ok()
        .map(|n| format_npub_short(&n))
        .unwrap_or_else(|| truncate_pubkey(&my_pk));

    let trimmed_query = search_query.read().trim().to_string();
    let search_matches = if trimmed_query.is_empty() {
        Vec::new()
    } else {
        let catalog = build_settings_catalog();
        filter_settings_catalog(&catalog, &trimmed_query)
    };

    let mobile_back = if is_hub_root {
        None
    } else {
        Some(back_to.unwrap_or(Route::Settings {}))
    };
    let canvas_max_w = if wide_content { "max-w-4xl" } else { "max-w-3xl" };

    rsx! {
        div { class: "min-h-screen bg-background",
            // Mobile / Tablet (< 1024px) unified 52px frosted header
            div { class: "lg:hidden",
                SettingsPageHeader {
                    title: page_title.clone(),
                    subtitle: page_subtitle.clone(),
                    icon: Some(render_category_icon(active_category, "w-4 h-4 text-blue-500")),
                    back_to: mobile_back,
                    right: Some(rsx! {
                        if let Some(extra) = header_right.clone() {
                            {extra}
                        } else {
                            SettingsSyncBadge {}
                        }
                    }),
                }
            }

            // Desktop (>= 1024px) 52px frosted workbench header with live search
            header { class: "hidden lg:block sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70",
                div { class: "h-[52px] max-w-5xl mx-auto px-4 flex items-center justify-between gap-4",
                    div { class: "flex items-center gap-2 min-w-0 shrink-0",
                        Link {
                            to: Route::Settings {},
                            class: "inline-flex items-center gap-2 text-foreground hover:text-blue-500 transition",
                            div { class: "w-7 h-7 rounded-lg bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center",
                                SettingsIcon { class: "w-4 h-4".to_string() }
                            }
                            if is_hub_root {
                                h1 { class: "text-base font-bold tracking-tight", "{tr(\"settings.title\")}" }
                            } else {
                                span { class: "text-base font-bold tracking-tight", "{tr(\"settings.title\")}" }
                            }
                        }
                        if !is_hub_root {
                            ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground/70".to_string() }
                            h1 { class: "text-sm font-semibold text-foreground truncate max-w-[220px]",
                                "{page_title}"
                            }
                        }
                    }

                    // Live cross-category word-prefix search
                    div { class: "relative flex-1 max-w-md",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            aria_label: "{tr(\"common.search\")}",
                            class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/65 border border-border/70 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 focus:bg-background transition",
                            placeholder: "Search settings, NIPs, relays, WoT...",
                            value: "{search_query}",
                            oninput: move |evt| search_query.set(evt.value()),
                        }
                        if !search_query.read().is_empty() {
                            button {
                                r#type: "button",
                                aria_label: "Clear settings search",
                                class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| search_query.set(String::new()),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        if let Some(extra) = header_right {
                            {extra}
                        }
                        SettingsSyncBadge {}
                    }
                }
            }

            // Single-mount responsive body: 1 column on < lg, Master-Detail [248px + canvas] on >= lg
            div { class: "max-w-5xl mx-auto px-4 py-5 lg:py-6 lg:grid lg:grid-cols-[248px_minmax(0,1fr)] lg:gap-6 items-start pb-24",
                // Desktop sticky left category rail
                aside { class: "hidden lg:block sticky top-[76px] max-h-[calc(100vh-96px)] overflow-y-auto scrollbar-minimal space-y-4 pr-1",
                    // Compact Identity Mini-Card
                    if auth.is_authenticated {
                        Link {
                            to: Route::SettingsAccount {},
                            class: "flex items-center gap-2.5 p-2.5 rounded-xl border border-border/70 bg-card hover:bg-accent/50 transition",
                            UserAvatar {
                                picture: avatar_pic,
                                name: display_name.clone(),
                                class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                alt: display_name.clone(),
                                author_pubkey: Some(my_pk.clone()),
                            }
                            div { class: "min-w-0 flex-1",
                                div { class: "text-xs font-semibold text-foreground truncate",
                                    "{display_name}"
                                }
                                div { class: "text-[11px] font-mono text-muted-foreground truncate",
                                    "{npub_short}"
                                }
                            }
                        }
                    }

                    nav {
                        aria_label: "Settings categories",
                        class: "space-y-1",
                        for cat in SettingsCategory::ALL {
                            {
                                let is_active = cat == active_category && trimmed_query.is_empty();
                                let badge = live_category_badge(cat);
                                let item_cls = if is_active {
                                    "flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl text-sm font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/20 transition"
                                } else {
                                    "flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl text-sm font-medium text-muted-foreground hover:text-foreground hover:bg-accent/60 border border-transparent transition"
                                };
                                rsx! {
                                    Link {
                                        key: "{cat.id()}",
                                        to: cat.primary_route(),
                                        onclick: move |_| {
                                            if !search_query.peek().is_empty() {
                                                search_query.set(String::new());
                                            }
                                        },
                                        class: "{item_cls}",
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            {render_category_icon(cat, "w-4 h-4 shrink-0")}
                                            span { class: "truncate", "{localized_category_short_title(cat)}" }
                                        }
                                        if let Some((b_label, _b_tone)) = badge {
                                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded-md bg-muted/80 text-muted-foreground shrink-0 tabular-nums",
                                                "{b_label}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Detail Canvas (mounted ONCE!)
                div { class: "min-w-0 {canvas_max_w} w-full mx-auto lg:mx-0 space-y-6",
                    if !trimmed_query.is_empty() {
                        SettingsSearchResults {
                            query: trimmed_query,
                            items: search_matches,
                            on_clear: move |_| search_query.set(String::new()),
                        }
                    } else {
                        {children}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payments_category_badge_includes_bch_and_combinations() {
        assert_eq!(
            format_payments_category_badge(false, 2, 1, 1),
            ("Off".to_string(), SettingsTone::Neutral)
        );
        assert_eq!(
            format_payments_category_badge(true, 0, 0, 0),
            ("0 active".to_string(), SettingsTone::Neutral)
        );
        assert_eq!(
            format_payments_category_badge(true, 0, 1, 0),
            ("BCH · 1".to_string(), SettingsTone::Amber)
        );
        assert_eq!(
            format_payments_category_badge(true, 2, 0, 0),
            ("BTC · 2".to_string(), SettingsTone::Amber)
        );
        assert_eq!(
            format_payments_category_badge(true, 0, 0, 1),
            ("XSL · 1".to_string(), SettingsTone::Amber)
        );
        assert_eq!(
            format_payments_category_badge(true, 1, 1, 0),
            ("BTC + BCH".to_string(), SettingsTone::Amber)
        );
        assert_eq!(
            format_payments_category_badge(true, 1, 1, 1),
            ("BTC + BCH + XSL".to_string(), SettingsTone::Amber)
        );
    }

    #[test]
    fn settings_search_empty_hint_respects_cashu_feature_gate() {
        let hint = settings_search_empty_hint().to_ascii_lowercase();
        assert_eq!(hint.contains("cashu"), cfg!(feature = "cashu"));
        assert!(!hint.contains("scruple"));
        assert!(!hint.contains("bitcoin cash"));
        assert!(!hint.contains("funding key"));
    }
}
