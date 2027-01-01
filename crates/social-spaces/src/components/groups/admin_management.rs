//! Modern NIP-29 Admin & Role Management.
//!
//! Uses modern `kind:9000` (`put-user` with role names from `kind:39003`)
//! instead of removed legacy `kind:9003`/`9004`, and provides a profile-searchable
//! `npub`/name picker instead of raw hex inputs.

use crate::components::icons::{PlusIcon, TrashIcon, XIcon};
use crate::components::{Modal, UserAvatar};
use crate::hooks::use_author_metadata;
use crate::stores::profiles;
use crate::stores::social::group_store::{
    add_user_to_group, admin_can, get_cached_admins, get_cached_roles, GroupAdmin,
    GroupAdminPermission,
};
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use std::time::Duration;

#[component]
pub fn GroupAdminManagement(
    relay_url: String,
    group_id: String,
    current_user: String,
) -> Element {
    let mut show_add_admin = use_signal(|| false);
    let mut editing_admin = use_signal(|| None::<GroupAdmin>);
    let can_add_perm = admin_can(
        &relay_url,
        &group_id,
        &current_user,
        GroupAdminPermission::AddPermission,
    );
    let can_remove_perm = admin_can(
        &relay_url,
        &group_id,
        &current_user,
        GroupAdminPermission::RemovePermission,
    );
    let can_manage = can_add_perm || can_remove_perm;
    let admins = get_cached_admins(&relay_url, &group_id);

    rsx! {
        div { class: "space-y-3",
            div { class: "flex items-center justify-between",
                h3 { class: "text-sm font-semibold text-foreground",
                    "Administrators ({admins.len()})"
                }
                if can_add_perm {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer",
                        onclick: move |_| show_add_admin.set(true),
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Assign Role" }
                    }
                }
            }

            if admins.is_empty() {
                p { class: "text-xs text-muted-foreground", "No administrators listed by this relay." }
            } else {
                div { class: "space-y-1.5",
                    for admin in &admins {
                        {
                            let adm_clone = admin.clone();
                            rsx! {
                                AdminRow {
                                    key: "{admin.pubkey}",
                                    admin: admin.clone(),
                                    relay_url: relay_url.clone(),
                                    group_id: group_id.clone(),
                                    can_manage,
                                    can_demote: can_remove_perm,
                                    current_user: current_user.clone(),
                                    on_edit: move |_| editing_admin.set(Some(adm_clone.clone())),
                                }
                            }
                        }
                    }
                }
            }

            if *show_add_admin.read() && can_add_perm {
                AssignRoleModal {
                    relay_url: relay_url.clone(),
                    group_id: group_id.clone(),
                    initial_admin: None,
                    on_close: move |_| show_add_admin.set(false),
                }
            }

            if let Some(adm) = editing_admin.read().clone() {
                for adm in std::iter::once(adm) {
                    AssignRoleModal {
                        key: "edit-{adm.pubkey}",
                        relay_url: relay_url.clone(),
                        group_id: group_id.clone(),
                        initial_admin: Some(adm),
                        on_close: move |_| editing_admin.set(None),
                    }
                }
            }
        }
    }
}

#[component]
fn AdminRow(
    admin: GroupAdmin,
    relay_url: String,
    group_id: String,
    can_manage: bool,
    can_demote: bool,
    current_user: String,
    on_edit: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let mut demoting = use_signal(|| false);
    let profile = use_author_metadata(admin.pubkey.clone());
    let display_name = profile
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&admin.pubkey));
    let pic = profile
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let is_self = current_user.eq_ignore_ascii_case(&admin.pubkey);
    let pk_demote = admin.pubkey.clone();

    rsx! {
        div { class: "flex items-center gap-2.5 p-2.5 rounded-xl bg-muted/40 border border-border/50",
            UserAvatar {
                picture: pic,
                name: display_name.clone(),
                class: "w-8 h-8 rounded-full overflow-hidden shrink-0".to_string(),
                disc_class: "bg-primary/15 text-primary text-xs font-semibold".to_string(),
                alt: display_name.clone(),
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-1.5 flex-wrap",
                    span { class: "text-sm font-medium text-foreground truncate", "{display_name}" }
                    if is_self {
                        span { class: "text-[11px] text-muted-foreground", "(you)" }
                    }
                    if !admin.roles.is_empty() {
                        for role in admin.roles.iter() {
                            span {
                                key: "badge-{role}",
                                class: "text-[11px] font-semibold px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400",
                                "{role}"
                            }
                        }
                    } else if !admin.role.is_empty() {
                        span { class: "text-[11px] font-semibold px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400",
                            "{admin.role}"
                        }
                    }
                }
            }
            if can_manage && !is_self {
                div { class: "flex items-center gap-1 shrink-0",
                    button {
                        r#type: "button",
                        class: "text-xs px-2.5 py-1 rounded-lg bg-background border border-border hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_edit.call(()),
                        "Roles"
                    }
                    if can_demote {
                        button {
                            r#type: "button",
                            disabled: *demoting.read(),
                            title: "Remove admin roles (keep as member)",
                            aria_label: "Demote admin to regular member",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                let r = relay_url.clone();
                                let g = group_id.clone();
                                let pk = pk_demote.clone();
                                let toast_c = toast;
                                demoting.set(true);
                                spawn(async move {
                                    // Empty roles vec in kind:9000 resets user to regular member
                                    match add_user_to_group(&r, &g, &pk, Vec::new()).await {
                                        Ok(_) => toast_c.success(
                                            "Admin roles cleared".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        ),
                                        Err(err) => toast_c.error(
                                            err,
                                            ToastOptions::new().duration(Duration::from_secs(3)),
                                        ),
                                    }
                                    demoting.set(false);
                                });
                            },
                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn AssignRoleModal(
    relay_url: String,
    group_id: String,
    initial_admin: Option<GroupAdmin>,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let mut selected_user = use_signal(|| {
        initial_admin.as_ref().map(|a| {
            let label = profiles::get_profile(&a.pubkey)
                .and_then(|m| profiles::display_name_or_name(&m))
                .unwrap_or_else(|| truncate_pubkey(&a.pubkey));
            (a.pubkey.clone(), label)
        })
    });
    let mut selected_roles = use_signal(|| {
        initial_admin
            .as_ref()
            .map(|a| {
                if !a.roles.is_empty() {
                    a.roles.clone()
                } else if !a.role.is_empty() {
                    vec![a.role.clone()]
                } else {
                    Vec::new()
                }
            })
            .unwrap_or_else(|| vec!["admin".to_string()])
    });
    let mut custom_role = use_signal(String::new);
    let mut saving = use_signal(|| false);

    let relay_roles = get_cached_roles(&relay_url, &group_id);
    let mut available_roles: Vec<(String, Option<String>)> = if relay_roles.is_empty() {
        vec![
            ("admin".to_string(), Some("Full group administration".to_string())),
            ("moderator".to_string(), Some("Moderate messages & members".to_string())),
        ]
    } else {
        relay_roles
            .into_iter()
            .map(|r| (r.name, r.description))
            .collect()
    };
    // Keep any already-assigned custom roles visible so editing a multi-role admin
    // never hides or silently strips them.
    for existing in selected_roles.read().iter() {
        if !available_roles
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(existing))
        {
            available_roles.push((existing.clone(), None));
        }
    }

    // Profile autocomplete (name, npub, or hex)
    let matches: Vec<(String, String)> = {
        let q = query.read().trim().to_string();
        if q.len() >= 2 && selected_user.read().is_none() {
            if let Ok(pk) = PublicKey::parse(&q) {
                let hex = pk.to_hex();
                let label = profiles::get_cached_profile(&hex)
                    .and_then(|p| p.display_name.or(p.name))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| truncate_pubkey(&hex));
                vec![(hex, label)]
            } else {
                profiles::search_cached_profiles(&q.to_ascii_lowercase(), 5)
                    .into_iter()
                    .map(|p| {
                        let label = p
                            .display_name
                            .clone()
                            .or_else(|| p.name.clone())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| truncate_pubkey(&p.pubkey));
                        (p.pubkey, label)
                    })
                    .collect()
            }
        } else {
            Vec::new()
        }
    };

    rsx! {
        Modal {
            open,
            title: Some(if initial_admin.is_some() {
                "Edit Admin Roles".to_string()
            } else {
                "Assign Group Role".to_string()
            }),
            on_close: move |_| on_close.call(()),
            div { class: "p-5 space-y-4 max-w-md w-full",
                // User picker
                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-foreground", "User" }
                    if let Some((ref _pk, ref label)) = *selected_user.read() {
                        div { class: "flex items-center justify-between px-3 py-2 rounded-xl bg-muted/60 border border-border text-sm",
                            span { class: "font-medium truncate", "{label}" }
                            if initial_admin.is_none() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear user",
                                    class: "p-1 rounded-lg hover:bg-accent text-muted-foreground cursor-pointer",
                                    onclick: move |_| selected_user.set(None),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    } else {
                        div { class: "relative",
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Search by name or paste npub1…",
                                value: "{query}",
                                oninput: move |e| query.set(e.value()),
                            }
                            if !matches.is_empty() {
                                div { class: "mt-1 rounded-xl border border-border bg-card shadow-lg divide-y divide-border/60 overflow-hidden",
                                    for (pk, label) in matches {
                                        {
                                            let pk_c = pk.clone();
                                            let lbl_c = label.clone();
                                            rsx! {
                                                button {
                                                    key: "{pk}",
                                                    r#type: "button",
                                                    class: "w-full px-3 py-2 text-left text-xs hover:bg-accent flex items-center justify-between gap-2 cursor-pointer",
                                                    onclick: move |_| {
                                                        selected_user.set(Some((pk_c.clone(), lbl_c.clone())));
                                                        query.set(String::new());
                                                    },
                                                    span { class: "font-medium text-foreground truncate", "{label}" }
                                                    span { class: "text-muted-foreground font-mono shrink-0", "{truncate_pubkey(&pk)}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Role toggles from kind:39003
                div { class: "space-y-1.5",
                    label { class: "text-xs font-medium text-foreground", "Roles (NIP-29 kind:9000)" }
                    div { class: "flex flex-wrap gap-1.5",
                        for (role_name, desc) in available_roles {
                            {
                                let active = selected_roles.read().contains(&role_name);
                                let rn = role_name.clone();
                                rsx! {
                                    button {
                                        key: "role-{role_name}",
                                        r#type: "button",
                                        title: desc.unwrap_or_default(),
                                        class: if active {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/40 cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground border border-border/60 cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let mut list = selected_roles.write();
                                            if list.contains(&rn) {
                                                list.retain(|x| x != &rn);
                                            } else {
                                                list.push(rn.clone());
                                            }
                                        },
                                        "{role_name}"
                                    }
                                }
                            }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full px-3 py-1.5 text-xs rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        placeholder: "Optional custom role name…",
                        value: "{custom_role}",
                        oninput: move |e| custom_role.set(e.value()),
                    }
                }

                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        {tr("common.cancel")}
                    }
                    button {
                        r#type: "button",
                        disabled: selected_user.read().is_none() || *saving.read(),
                        class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let Some((pk, _)) = selected_user.peek().clone() else { return };
                            let mut roles = selected_roles.peek().clone();
                            let extra = custom_role.peek().trim().to_string();
                            if !extra.is_empty() && !roles.contains(&extra) {
                                roles.push(extra);
                            }
                            let r = relay_url.clone();
                            let g = group_id.clone();
                            let toast_c = toast;
                            saving.set(true);
                            spawn(async move {
                                match add_user_to_group(&r, &g, &pk, roles).await {
                                    Ok(_) => {
                                        saving.set(false);
                                        toast_c.success(
                                            "Role updated".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                        on_close.call(());
                                    }
                                    Err(err) => {
                                        saving.set(false);
                                        toast_c.error(
                                            err,
                                            ToastOptions::new().duration(Duration::from_secs(3)),
                                        );
                                    }
                                }
                            });
                        },
                        if *saving.read() { "Saving…" } else { "Save Roles" }
                    }
                }
            }
        }
    }
}
