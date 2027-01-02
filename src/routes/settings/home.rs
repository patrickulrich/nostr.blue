//! Settings Root (`/settings`).
//!
//! - **Desktop (`>= 1024px`)**: Renders inside [`SettingsShell`] with the sticky
//!   left category rail and `AccountCategoryContent` as the default detail canvas.
//! - **Mobile / Tablet (`< 1024px`)**: Renders a calm, fast Categorized Settings
//!   Hub featuring an inline live word-prefix catalog search bar, Identity banner,
//!   and 8 grouped category tiles with live status/count badges.

use super::catalog::{build_settings_catalog, filter_settings_catalog, SettingsCategory};
use super::sections_views::AccountCategoryContent;
use super::shell::{
    live_category_badge, render_category_icon, SettingsSearchResults, SettingsShell,
};
use crate::components::icons::{
    ChevronRightAltIcon, EditIcon, SearchIcon, ShieldIcon, UserIcon, XIcon,
};
use crate::components::{
    Nip05Badge, SettingsNavRow, SettingsStatusPill, SettingsTone, UserAvatar,
};
use crate::routes::Route;
use crate::stores::ui::i18n::tr;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::{format_npub_short, truncate_pubkey};
use dioxus::prelude::*;

#[component]
pub fn Settings() -> Element {
    let mut mobile_search = use_signal(String::new);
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
                "Sign in to sync settings".to_string()
            } else {
                truncate_pubkey(&my_pk)
            }
        });
    let avatar_pic = my_meta.as_ref().and_then(|m| m.picture.clone());
    let nip05 = my_meta
        .as_ref()
        .and_then(|m| m.nip05.clone())
        .filter(|s| !s.trim().is_empty());
    let npub_short = auth_store::export_npub()
        .ok()
        .map(|n| format_npub_short(&n))
        .unwrap_or_else(|| truncate_pubkey(&my_pk));

    let trimmed_mobile = mobile_search.read().trim().to_string();
    let mobile_matches = if trimmed_mobile.is_empty() {
        Vec::new()
    } else {
        let catalog = build_settings_catalog();
        filter_settings_catalog(&catalog, &trimmed_mobile)
    };

    let (blocked_count, muted_total) = nostr_client::MUTE_LIST_CACHE
        .read()
        .as_ref()
        .map(|c| {
            (
                c.blocked_users.len(),
                c.muted_posts.len() + c.muted_words.len(),
            )
        })
        .unwrap_or((0, 0));

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Account,
            page_title: tr("settings.title"),
            page_subtitle: Some(tr("settings.subtitle")),
            is_hub_root: true,

            // ── Mobile / Tablet (< 1024px): Categorized Settings Hub ──
            div { class: "lg:hidden space-y-5",
                // Live Search Input
                div { class: "relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "search",
                        aria_label: "{tr(\"common.search\")}",
                        class: "w-full pl-10 pr-9 py-2.5 rounded-full bg-muted/65 border border-border/70 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 focus:bg-background transition",
                        placeholder: "Search settings, NIPs, relays, WoT...",
                        value: "{mobile_search}",
                        oninput: move |evt| mobile_search.set(evt.value()),
                    }
                    if !mobile_search.read().is_empty() {
                        button {
                            r#type: "button",
                            aria_label: "Clear settings search",
                            class: "absolute right-3 top-1/2 -translate-y-1/2 p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| mobile_search.set(String::new()),
                            XIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }

                if !trimmed_mobile.is_empty() {
                    SettingsSearchResults {
                        query: trimmed_mobile,
                        items: mobile_matches,
                        on_clear: move |_| mobile_search.set(String::new()),
                    }
                } else {
                    // Identity Hero Card
                    if auth.is_authenticated {
                        div { class: "rounded-2xl border border-border/70 bg-card p-4 shadow-xs flex items-center justify-between gap-3",
                            Link {
                                to: Route::SettingsAccount {},
                                class: "flex items-center gap-3 min-w-0 flex-1",
                                UserAvatar {
                                    picture: avatar_pic,
                                    name: display_name.clone(),
                                    class: "w-12 h-12 rounded-full shrink-0 border border-border".to_string(),
                                    alt: display_name.clone(),
                                    author_pubkey: Some(my_pk.clone()),
                                }
                                div { class: "min-w-0 flex-1",
                                    div { class: "text-sm font-bold text-foreground truncate",
                                        "{display_name}"
                                    }
                                    if let Some(ref addr) = nip05 {
                                        div { class: "text-xs truncate",
                                            Nip05Badge {
                                                pubkey: my_pk.clone(),
                                                nip05: addr.clone(),
                                                show_address: true,
                                            }
                                        }
                                    } else {
                                        div { class: "text-xs font-mono text-muted-foreground truncate",
                                            "{npub_short}"
                                        }
                                    }
                                }
                            }
                            Link {
                                to: Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&my_pk),
                                },
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted hover:bg-accent text-xs font-semibold text-foreground transition shrink-0",
                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                                "Profile"
                            }
                        }
                    } else {
                        Link {
                            to: Route::SettingsAccount {},
                            class: "flex items-center justify-between gap-3 rounded-2xl border border-border/70 bg-card p-4 shadow-xs hover:bg-accent/50 transition",
                            div { class: "flex items-center gap-3 min-w-0",
                                div { class: "w-10 h-10 rounded-xl bg-blue-500/12 border border-blue-500/25 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                                    UserIcon { class: "w-5 h-5".to_string() }
                                }
                                div { class: "min-w-0",
                                    div { class: "text-sm font-semibold text-foreground",
                                        "Guest Mode"
                                    }
                                    p { class: "text-xs text-muted-foreground truncate",
                                        "Preferences are saved locally. Sign in to sync encrypted via NIP-78."
                                    }
                                }
                            }
                            ChevronRightAltIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                        }
                    }

                    // Grouped Category Hub Cards
                    div { class: "space-y-3",
                        div { class: "px-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Preferences & Controls"
                        }
                        div { class: "rounded-2xl border border-border/70 bg-card p-2.5 shadow-xs space-y-2",
                            for cat in [
                                SettingsCategory::Account,
                                SettingsCategory::Appearance,
                                SettingsCategory::Notifications,
                                SettingsCategory::Payments,
                            ] {
                                {
                                    let badge = live_category_badge(cat);
                                    rsx! {
                                        SettingsNavRow {
                                            key: "hub-{cat.id()}",
                                            to: cat.primary_route(),
                                            title: cat.title().to_string(),
                                            subtitle: Some(cat.description().to_string()),
                                            icon: Some(render_category_icon(cat, "w-4 h-4")),
                                            tone: cat.tone(),
                                            badge: badge.as_ref().map(|(l, _)| l.clone()),
                                            badge_tone: badge.map(|(_, t)| t).unwrap_or(SettingsTone::Neutral),
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "px-1 pt-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Trust, Network & System"
                        }
                        div { class: "rounded-2xl border border-border/70 bg-card p-2.5 shadow-xs space-y-2",
                            for cat in [
                                SettingsCategory::TrustSafety,
                                SettingsCategory::RelaysPrivacy,
                                SettingsCategory::Apps,
                                SettingsCategory::System,
                            ] {
                                {
                                    let badge = live_category_badge(cat);
                                    rsx! {
                                        SettingsNavRow {
                                            key: "hub-{cat.id()}",
                                            to: cat.primary_route(),
                                            title: cat.title().to_string(),
                                            subtitle: Some(cat.description().to_string()),
                                            icon: Some(render_category_icon(cat, "w-4 h-4")),
                                            tone: cat.tone(),
                                            badge: badge.as_ref().map(|(l, _)| l.clone()),
                                            badge_tone: badge.map(|(_, t)| t).unwrap_or(SettingsTone::Neutral),
                                        }
                                    }
                                }
                            }
                        }

                        // Quick sub-route shortcuts for frequent moderation/privacy jumps
                        if auth.is_authenticated {
                            div { class: "px-1 pt-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                "Quick Shortcuts"
                            }
                            div { class: "flex flex-wrap gap-2",
                                Link {
                                    to: Route::SettingsMessages {},
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border/70 bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                                    "Messages & Protocols"
                                }
                                Link {
                                    to: Route::SettingsSafety {},
                                    title: "{tr(\"settings.content_moderation_desc\")}",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border/70 bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                                    ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                    "{tr(\"settings.content_moderation\")}"
                                }
                                Link {
                                    to: Route::SettingsPrivacy {},
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border/70 bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                                    "Privacy & Tor"
                                }
                                Link {
                                    to: Route::SettingsBlocklist {},
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border/70 bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                                    "{tr(\"settings.blocked_users\")}"
                                    if blocked_count > 0 {
                                        SettingsStatusPill {
                                            label: blocked_count.to_string(),
                                            tone: SettingsTone::Destructive,
                                        }
                                    }
                                }
                                Link {
                                    to: Route::SettingsMuted {},
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border/70 bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                                    "Muted"
                                    if muted_total > 0 {
                                        SettingsStatusPill {
                                            label: muted_total.to_string(),
                                            tone: SettingsTone::Amber,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Desktop (>= 1024px): Master-Detail default Account & Security pane ──
            div { class: "hidden lg:block space-y-6",
                AccountCategoryContent {}
            }
        }
    }
}
