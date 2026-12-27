//! NIP-29 Group Members Directory with searchable list, clickable `UserAvatar`
//! profiles, `WotAuthorCue`, role badges, and admin removal with toast feedback.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{SearchIcon, XIcon};
use crate::components::{UserAvatar, WotAuthorCue};
use crate::hooks::use_author_metadata;
use crate::routes::Route;
use crate::stores::profiles;
use crate::stores::social::group_store::{remove_user_from_group, GroupAdmin};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashSet;
use std::time::Duration;

#[component]
pub fn GroupMembersList(
    members: Vec<String>,
    admins: Vec<GroupAdmin>,
    current_user: Option<String>,
    is_admin: bool,
    relay_url: String,
    group_id: String,
) -> Element {
    let mut query = use_signal(String::new);

    let admin_pubkeys: HashSet<String> = admins
        .iter()
        .map(|a| a.pubkey.to_ascii_lowercase())
        .collect();

    // Ensure all admins appear in the directory even if a relay omits them from 39002
    let mut all_pks: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for a in &admins {
        if seen.insert(a.pubkey.to_ascii_lowercase()) {
            all_pks.push(a.pubkey.clone());
        }
    }
    for m in &members {
        if seen.insert(m.to_ascii_lowercase()) {
            all_pks.push(m.clone());
        }
    }

    all_pks.sort_compact_by(|a, b| {
        let a_adm = admin_pubkeys.contains(&a.to_ascii_lowercase());
        let b_adm = admin_pubkeys.contains(&b.to_ascii_lowercase());
        b_adm.cmp(&a_adm).then_with(|| a.cmp(b))
    });

    let q_lower = query.read().trim().to_ascii_lowercase();
    let filtered: Vec<String> = if q_lower.is_empty() {
        all_pks
    } else {
        all_pks
            .into_iter()
            .filter(|pk| {
                if pk.to_ascii_lowercase().contains(&q_lower) {
                    return true;
                }
                profiles::get_profile(pk)
                    .and_then(|m| profiles::display_name_or_name(&m))
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&q_lower))
            })
            .collect()
    };

    rsx! {
        div { class: "flex-1 overflow-y-auto p-4 max-w-2xl w-full mx-auto space-y-3 scrollbar-minimal",
            div { class: "flex items-center justify-between gap-3",
                h3 { class: "text-sm font-semibold text-foreground",
                    "{filtered.len()} members"
                }
                div { class: "relative w-56",
                    SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "search",
                        class: "w-full pl-8 pr-7 py-1.5 text-xs rounded-xl bg-muted/60 border border-border/70 focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        placeholder: "Filter members…",
                        value: "{query}",
                        oninput: move |e| query.set(e.value()),
                    }
                    if !query.read().is_empty() {
                        button {
                            r#type: "button",
                            aria_label: "Clear filter",
                            class: "p-0.5 rounded text-muted-foreground hover:text-foreground absolute right-2 top-1/2 -translate-y-1/2 cursor-pointer",
                            onclick: move |_| query.set(String::new()),
                            XIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                }
            }

            div { class: "space-y-1",
                for pubkey in filtered {
                    {
                        let pk_lower = pubkey.to_ascii_lowercase();
                        let is_admin_user = admin_pubkeys.contains(&pk_lower);
                        let role = admins
                            .iter()
                            .find(|a| a.pubkey.eq_ignore_ascii_case(&pubkey))
                            .map(|a| a.role.clone())
                            .unwrap_or_default();
                        let is_self = current_user
                            .as_deref()
                            .is_some_and(|u| u.eq_ignore_ascii_case(&pubkey));
                        let can_kick = is_admin && !is_self && !is_admin_user;
                        rsx! {
                            MemberItem {
                                key: "{pubkey}",
                                pubkey: pubkey.clone(),
                                is_self,
                                is_admin: is_admin_user,
                                role,
                                can_kick,
                                relay_url: relay_url.clone(),
                                group_id: group_id.clone(),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn MemberItem(
    pubkey: String,
    is_self: bool,
    is_admin: bool,
    role: String,
    can_kick: bool,
    relay_url: String,
    group_id: String,
) -> Element {
    let toast = consume_toast();
    let mut removing = use_signal(|| false);
    let profile = use_author_metadata(pubkey.clone());
    let display_name = profile
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let pic = profile
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));

    rsx! {
        div { class: "flex items-center gap-3 px-3 py-2 rounded-xl hover:bg-muted/50 transition",
            Link {
                to: Route::AddressViewer {
                    address: profile_route_id(&pubkey),
                },
                class: "flex items-center gap-3 flex-1 min-w-0",
                UserAvatar {
                    picture: pic,
                    name: display_name.clone(),
                    class: "w-8 h-8 rounded-full overflow-hidden shrink-0".to_string(),
                    disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                    alt: display_name.clone(),
                }
                div { class: "min-w-0 flex-1",
                    div { class: "flex items-center gap-1.5",
                        span { class: "text-sm font-medium text-foreground truncate", "{display_name}" }
                        if is_self {
                            span { class: "text-[11px] text-muted-foreground", "(you)" }
                        }
                        WotAuthorCue { author_pubkey: pubkey.clone() }
                    }
                }
            }
            if is_admin {
                MemberRoleBadge { role: if role.is_empty() { "admin".to_string() } else { role } }
            }
            if can_kick {
                button {
                    r#type: "button",
                    disabled: *removing.read(),
                    class: "text-xs px-2.5 py-1 rounded-lg bg-destructive/10 hover:bg-destructive/20 text-destructive font-medium transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        let r = relay_url.clone();
                        let g = group_id.clone();
                        let pk = pubkey.clone();
                        let toast_c = toast;
                        removing.set(true);
                        spawn(async move {
                            match remove_user_from_group(&r, &g, &pk).await {
                                Ok(_) => toast_c.success(
                                    "Member removed".to_string(),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                ),
                                Err(err) => toast_c.error(
                                    err,
                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                ),
                            }
                            removing.set(false);
                        });
                    },
                    if *removing.read() { "Removing…" } else { "Remove" }
                }
            }
        }
    }
}

#[component]
fn MemberRoleBadge(role: String) -> Element {
    let lower = role.to_ascii_lowercase();
    let cls = if lower == "king" || lower == "owner" || lower == "admin" || lower == "founder" {
        "bg-amber-500/15 text-amber-600 dark:text-amber-400"
    } else if lower == "bishop" || lower == "moderator" || lower == "mod" {
        "bg-blue-500/15 text-blue-600 dark:text-blue-400"
    } else {
        "bg-muted text-muted-foreground"
    };

    rsx! {
        span { class: "text-[11px] font-semibold px-2 py-0.5 rounded-full {cls}", "{role}" }
    }
}
