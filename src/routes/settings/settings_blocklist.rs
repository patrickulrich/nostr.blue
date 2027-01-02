use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::icons::{AlertTriangleIcon, XCircleIcon};
use crate::components::{
    SettingsCountBadge, SettingsSectionCard, SettingsTone, UserAvatar,
};
use crate::hooks::{use_nostr_resource, NostrResourceState};
use crate::routes::Route;
use crate::stores::{nostr_client, profiles};
use crate::utils::format::{format_npub_short, truncate_pubkey};
use dioxus::prelude::*;
use nostr_sdk::prelude::{PublicKey, ToBech32};
use std::collections::HashMap;

#[derive(Clone, PartialEq)]
struct BlocklistData {
    users: Vec<String>,
    profiles: HashMap<String, profiles::Profile>,
}

fn format_user_id_display(pubkey_hex: &str) -> String {
    PublicKey::parse(pubkey_hex)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .map(|npub| format_npub_short(&npub))
        .unwrap_or_else(|| truncate_pubkey(pubkey_hex))
}

#[component]
pub fn SettingsBlocklist() -> Element {
    let data = use_nostr_resource(move || async move {
        let users = nostr_client::get_blocked_users()
            .await
            .map_err(|e| format!("Failed to load blocked users: {}", e))?;
        let mut profs = HashMap::new();
        if !users.is_empty() {
            let _ = profiles::fetch_profiles_batch(users.clone())
                .await
                .map(|p| profs = p);
        }
        Ok(BlocklistData {
            users,
            profiles: profs,
        })
    });
    let mut blocked_users = use_signal(Vec::<String>::new);
    let mut user_profiles = use_signal(HashMap::<String, profiles::Profile>::new);
    {
        let state = data.state();
        use_effect(move || {
            if let NostrResourceState::Loaded(d) = &*state.read() {
                blocked_users.set(d.users.clone());
                user_profiles.set(d.profiles.clone());
            }
        });
    }
    let handle_unblock = move |pubkey: String| {
        let pubkey_clone = pubkey.clone();
        spawn(async move {
            match nostr_client::unblock_user(pubkey).await {
                Ok(_) => {
                    log::info!("User unblocked successfully");
                    blocked_users.with_mut(|users| {
                        users.retain(|u| u != &pubkey_clone);
                    });
                    user_profiles.with_mut(|profiles_map| {
                        profiles_map.remove(&pubkey_clone);
                    });
                }
                Err(e) => {
                    log::error!("Failed to unblock user: {}", e);
                }
            }
        });
    };

    let blocked_count = blocked_users.read().len();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::TrustSafety,
            page_title: "Blocked Users".to_string(),
            page_subtitle: Some("Accounts hidden from your feeds, DMs, and notifications".to_string()),
            back_to: Some(Route::SettingsSafety {}),

            SettingsSectionCard {
                title: "Blocked Accounts".to_string(),
                description: Some("Users in your NIP-51 mute list are hidden across feeds, replies, DMs, and notification alerts.".to_string()),
                protocol_tag: Some("NIP-51 · Kind 10000".to_string()),
                icon: Some(rsx! { XCircleIcon { class: "w-5 h-5".to_string() } }),
                tone: SettingsTone::Destructive,
                header_action: (blocked_count > 0).then(|| rsx! {
                    SettingsCountBadge { count: blocked_count }
                }),

                match &*data.state().read() {
                    NostrResourceState::Initializing | NostrResourceState::Loading => rsx! {
                        div { class: "py-10 text-center space-y-3",
                            div { class: "animate-spin rounded-full h-7 w-7 border-2 border-blue-500 border-t-transparent mx-auto" }
                            p { class: "text-xs text-muted-foreground", "Loading blocked users..." }
                        }
                    },
                    NostrResourceState::AuthRequired => rsx! {
                        div { class: "py-10 text-center",
                            p { class: "text-sm text-muted-foreground", "Sign in to view and manage your blocked accounts." }
                        }
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{e}" }
                        }
                    },
                    NostrResourceState::Loaded(_) if blocked_users.read().is_empty() => rsx! {
                        div { class: "py-10 text-center space-y-2",
                            div { class: "w-11 h-11 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                                XCircleIcon { class: "w-5 h-5".to_string() }
                            }
                            h3 { class: "text-sm font-semibold text-foreground", "No blocked users" }
                            p { class: "text-xs text-muted-foreground",
                                "Accounts you block from notes or profiles will appear here."
                            }
                        }
                    },
                    NostrResourceState::Loaded(_) => rsx! {
                        div { class: "divide-y divide-border/60 rounded-xl border border-border/60 overflow-hidden",
                            for pubkey in blocked_users.read().iter() {
                                {
                                    let prof = user_profiles.read().get(pubkey).cloned();
                                    let display_name = prof
                                        .as_ref()
                                        .map(|p| p.get_display_name())
                                        .unwrap_or_else(|| truncate_pubkey(pubkey));
                                    let picture = prof.and_then(|p| p.picture);
                                    let npub_label = format_user_id_display(pubkey);
                                    let pk_btn = pubkey.clone();
                                    rsx! {
                                        div {
                                            key: "{pubkey}",
                                            class: "p-3.5 flex items-center justify-between gap-3 bg-background hover:bg-accent/40 transition",
                                            Link {
                                                to: Route::AddressViewer {
                                                    address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                                                },
                                                class: "flex items-center gap-3 min-w-0 flex-1 group",
                                                UserAvatar {
                                                    picture,
                                                    name: display_name.clone(),
                                                    class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                                    alt: display_name.clone(),
                                                    author_pubkey: Some(pubkey.clone()),
                                                }
                                                div { class: "min-w-0 flex-1",
                                                    div { class: "text-sm font-semibold text-foreground group-hover:underline truncate",
                                                        "{display_name}"
                                                    }
                                                    div { class: "font-mono text-xs text-muted-foreground truncate",
                                                        "{npub_label}"
                                                    }
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition shrink-0 cursor-pointer",
                                                onclick: move |_| handle_unblock(pk_btn.clone()),
                                                "Unblock"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}
