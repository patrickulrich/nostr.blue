//! NIP-29 Group Settings & Admin Controls.
//!
//! Fixes:
//! - Uses `admin_can(...)` so modern role-only `kind:39001` admins have full access
//! - Profile-searchable Add/Remove member picker (`npub`/name search — zero raw hex-only forms)
//! - `ArticleCoverUploader` for group picture & banner + optional subgroup `parent_id`
//! - 1-click **Mint Invite Link** (`create_invite` + `share_invite_uri` copy)
//! - `ConfirmModal` for Delete Group

use crate::components::groups::admin_management::GroupAdminManagement;
use crate::components::groups::join_requests::GroupJoinRequests;
use crate::components::icons::{CopyIcon, LinkIcon, TrashIcon, XIcon};
use crate::components::{ArticleCoverUploader, ConfirmModal};
use crate::platform::clipboard::copy_to_clipboard;
use crate::stores::profiles;
use crate::stores::social::group_store::{
    add_user_to_group, admin_can, create_invite, delete_group, edit_group_metadata,
    edit_group_status, get_cached_group, get_cached_roles, remove_group_from_user_list,
    share_invite_uri, Group, GroupAdminPermission,
};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::{Keys, PublicKey};
use std::time::Duration;

#[component]
pub fn GroupSettings(group: Group, current_user: String) -> Element {
    let toast = consume_toast();
    let nav = use_navigator();

    let can_edit = admin_can(
        &group.relay_url,
        &group.id,
        &current_user,
        GroupAdminPermission::EditMetadata,
    );
    let can_add_user = admin_can(
        &group.relay_url,
        &group.id,
        &current_user,
        GroupAdminPermission::AddUser,
    );
    let can_edit_status = admin_can(
        &group.relay_url,
        &group.id,
        &current_user,
        GroupAdminPermission::EditGroupStatus,
    );
    let can_delete = admin_can(
        &group.relay_url,
        &group.id,
        &current_user,
        GroupAdminPermission::DeleteGroup,
    );
    let can_invite = admin_can(
        &group.relay_url,
        &group.id,
        &current_user,
        GroupAdminPermission::CreateInvite,
    );

    let mut name = use_signal(|| group.name.clone().unwrap_or_default());
    let mut about = use_signal(|| group.about.clone().unwrap_or_default());
    let picture = use_signal(|| group.picture.clone().unwrap_or_default());
    let banner = use_signal(|| group.banner.clone().unwrap_or_default());
    let mut parent_id = use_signal(|| group.parent_id.clone().unwrap_or_default());
    let mut saving_meta = use_signal(|| false);

    // Profile-searchable Add Member state
    let mut member_query = use_signal(String::new);
    let mut picked_member = use_signal(|| None::<(String, String)>);
    let mut selected_roles = use_signal(Vec::<String>::new);
    let mut adding_member = use_signal(|| false);

    // 1-click Invite link minting state
    let mut custom_code = use_signal(String::new);
    let mut minted_invite_uri = use_signal(|| None::<String>);
    let mut minting_invite = use_signal(|| false);

    // Delete Group confirmation
    let mut show_delete_confirm = use_signal(|| false);
    let mut deleting_group = use_signal(|| false);

    // Shared group status flags & busy lock across all 4 StatusToggle buttons so
    // sequential toggles always read the latest committed state and never race.
    let mut status_flags = use_signal(|| {
        (
            group.is_private,
            group.is_closed,
            group.is_restricted,
            group.is_hidden,
        )
    });
    let status_busy = use_signal(|| false);
    let status_sync_key = (
        group.relay_url.clone(),
        group.id.clone(),
        group.is_private,
        group.is_closed,
        group.is_restricted,
        group.is_hidden,
    );
    use_effect(use_reactive(&status_sync_key, move |(_, _, p, c, r, h)| {
        if !*status_busy.peek() {
            status_flags.set((p, c, r, h));
        }
    }));

    let relay_url = group.relay_url.clone();
    let group_id = group.id.clone();

    let member_matches: Vec<(String, String)> = {
        let q = member_query.read().trim().to_string();
        if q.len() >= 2 && picked_member.read().is_none() {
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

    let supports_subgroups =
        crate::stores::relay::nip11_info::supports_nip29_subgroups(&group.relay_url);

    rsx! {
        div { class: "flex-1 overflow-y-auto p-4 max-w-2xl w-full mx-auto space-y-6 scrollbar-minimal pb-12",
            if can_edit {
                section { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-4",
                    h3 { class: "text-sm font-semibold text-foreground", "Group Profile & Metadata" }
                    div { class: "space-y-1.5",
                        label { class: "text-xs font-medium text-foreground", "Name" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    div { class: "space-y-1.5",
                        label { class: "text-xs font-medium text-foreground", "Description" }
                        textarea {
                            rows: "3",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-y",
                            value: "{about}",
                            oninput: move |e| about.set(e.value()),
                        }
                    }
                    div { class: "grid sm:grid-cols-2 gap-3",
                        ArticleCoverUploader {
                            cover_url: picture,
                            label: "Group Avatar".to_string(),
                            show_url_input: true,
                        }
                        ArticleCoverUploader {
                            cover_url: banner,
                            label: "Group Banner".to_string(),
                            show_url_input: true,
                        }
                    }
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between",
                            label { class: "text-xs font-medium text-foreground", "Parent Group ID (Subgroup)" }
                            if supports_subgroups {
                                span { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-medium",
                                    "Relay supports subgroups"
                                }
                            }
                        }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-xs font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            placeholder: "Optional parent group ID on this relay",
                            value: "{parent_id}",
                            oninput: move |e| parent_id.set(e.value()),
                        }
                    }
                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            disabled: *saving_meta.read(),
                            class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                            onclick: {
                                let relay = relay_url.clone();
                                let gid = group_id.clone();
                                move |_| {
                                    let relay = relay.clone();
                                    let gid = gid.clone();
                                    let n = name.peek().trim().to_string();
                                    let a = about.peek().trim().to_string();
                                    let p = picture.peek().trim().to_string();
                                    let b = banner.peek().trim().to_string();
                                    let par = parent_id.peek().trim().to_string();
                                    let toast_c = toast;
                                    saving_meta.set(true);
                                    spawn(async move {
                                        match edit_group_metadata(
                                            &relay,
                                            &gid,
                                            (!n.is_empty()).then_some(n.as_str()),
                                            Some(a.as_str()),
                                            (!p.is_empty()).then_some(p.as_str()),
                                            (!b.is_empty()).then_some(b.as_str()),
                                            Some(par.as_str()),
                                        )
                                        .await
                                        {
                                            Ok(_) => toast_c.success(
                                                "Group metadata saved".to_string(),
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            ),
                                            Err(err) => toast_c.error(
                                                err,
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            ),
                                        }
                                        saving_meta.set(false);
                                    });
                                }
                            },
                            if *saving_meta.read() { "Saving…" } else { "Save Metadata" }
                        }
                    }
                }
            }

            if can_edit_status {
                section { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-3",
                    h3 { class: "text-sm font-semibold text-foreground", "Privacy & Access Policy" }
                    div { class: "grid sm:grid-cols-2 gap-2.5",
                        StatusToggle {
                            label: "Private",
                            description: "Only members can read messages",
                            relay_url: relay_url.clone(),
                            group_id: group_id.clone(),
                            field: "private",
                            status_flags,
                            status_busy,
                        }
                        StatusToggle {
                            label: "Invite Only (Closed)",
                            description: "Ignore uninvited join requests",
                            relay_url: relay_url.clone(),
                            group_id: group_id.clone(),
                            field: "closed",
                            status_flags,
                            status_busy,
                        }
                        StatusToggle {
                            label: "Restricted Writes",
                            description: "Only members can post messages",
                            relay_url: relay_url.clone(),
                            group_id: group_id.clone(),
                            field: "restricted",
                            status_flags,
                            status_busy,
                        }
                        StatusToggle {
                            label: "Hidden",
                            description: "Hide metadata from directory listings",
                            relay_url: relay_url.clone(),
                            group_id: group_id.clone(),
                            field: "hidden",
                            status_flags,
                            status_busy,
                        }
                    }
                }
            }

            if can_invite {
                section { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-3",
                    div { class: "flex items-center justify-between",
                        div {
                            h3 { class: "text-sm font-semibold text-foreground", "Invite Links (NIP-29 kind:9009)" }
                            p { class: "text-xs text-muted-foreground", "Mint a shareable naddr?invite= link for closed or private groups." }
                        }
                    }
                    div { class: "flex items-center gap-2",
                        input {
                            r#type: "text",
                            class: "flex-1 px-3 py-2 text-xs font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            placeholder: "Custom code (leave empty for random)",
                            value: "{custom_code}",
                            oninput: move |e| custom_code.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            disabled: *minting_invite.read(),
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50 shrink-0",
                            onclick: {
                                let g_for_inv = group.clone();
                                move |_| {
                                    let g_clone = g_for_inv.clone();
                                    let raw = custom_code.peek().trim().to_string();
                                    let code = if raw.is_empty() {
                                        Keys::generate().public_key().to_hex()[..12].to_string()
                                    } else {
                                        raw
                                    };
                                    let toast_c = toast;
                                    minting_invite.set(true);
                                    spawn(async move {
                                        match create_invite(&g_clone.relay_url, &g_clone.id, &code).await {
                                            Ok(_) => {
                                                let uri = share_invite_uri(&g_clone, &code)
                                                    .unwrap_or_else(|| code.clone());
                                                minted_invite_uri.set(Some(uri.clone()));
                                                let _ = copy_to_clipboard(&uri).await;
                                                toast_c.success(
                                                    "Invite minted & copied to clipboard".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                );
                                            }
                                            Err(err) => toast_c.error(
                                                err,
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            ),
                                        }
                                        minting_invite.set(false);
                                    });
                                }
                            },
                            LinkIcon { class: "w-3.5 h-3.5".to_string() }
                            if *minting_invite.read() { "Minting…" } else { "Mint Invite Link" }
                        }
                    }
                    if let Some(ref uri) = *minted_invite_uri.read() {
                        div { class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-emerald-500/10 border border-emerald-500/30 text-xs",
                            span { class: "font-mono truncate text-foreground", "{uri}" }
                            button {
                                r#type: "button",
                                aria_label: "Copy invite link",
                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg bg-background border border-border text-xs font-medium hover:bg-accent cursor-pointer shrink-0",
                                onclick: {
                                    let u = uri.clone();
                                    move |_| {
                                        let u = u.clone();
                                        let toast_c = toast;
                                        spawn(async move {
                                            if copy_to_clipboard(&u).await.is_ok() {
                                                toast_c.success(
                                                    "Invite link copied".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                );
                                            }
                                        });
                                    }
                                },
                                CopyIcon { class: "w-3 h-3".to_string() }
                                span { "Copy" }
                            }
                        }
                    }
                }
            }

            if can_add_user {
                section { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-3",
                    h3 { class: "text-sm font-semibold text-foreground", "Pending Join Requests" }
                    GroupJoinRequests {
                        relay_url: relay_url.clone(),
                        group_id: group_id.clone(),
                    }
                }

                section { class: "bg-card border border-border/60 rounded-2xl p-4 space-y-3",
                    h3 { class: "text-sm font-semibold text-foreground", "Add Member" }
                    if let Some((ref _pk, ref label)) = *picked_member.read() {
                        div { class: "flex items-center justify-between px-3 py-2 rounded-xl bg-muted/60 border border-border text-sm",
                            span { class: "font-medium truncate", "{label}" }
                            button {
                                r#type: "button",
                                aria_label: "Clear selection",
                                class: "p-1 rounded-lg hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| picked_member.set(None),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    } else {
                        div { class: "space-y-1",
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Search user by name or paste npub1…",
                                value: "{member_query}",
                                oninput: move |e| member_query.set(e.value()),
                            }
                            if !member_matches.is_empty() {
                                div { class: "rounded-xl border border-border bg-card shadow-md divide-y divide-border/60 overflow-hidden",
                                    for (pk, label) in member_matches {
                                        {
                                            let pk_c = pk.clone();
                                            let lbl_c = label.clone();
                                            rsx! {
                                                button {
                                                    key: "pick-{pk}",
                                                    r#type: "button",
                                                    class: "w-full px-3 py-2 text-left text-xs hover:bg-accent flex items-center justify-between gap-2 cursor-pointer",
                                                    onclick: move |_| {
                                                        picked_member.set(Some((pk_c.clone(), lbl_c.clone())));
                                                        member_query.set(String::new());
                                                    },
                                                    span { class: "font-medium truncate", "{label}" }
                                                    span { class: "font-mono text-muted-foreground shrink-0", "{truncate_pubkey(&pk)}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    {
                        let roles = get_cached_roles(&relay_url, &group_id);
                        if !roles.is_empty() {
                            rsx! {
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    span { class: "text-[11px] text-muted-foreground mr-1", "Optional roles:" }
                                    for role in &roles {
                                        {
                                            let rn = role.name.clone();
                                            let active = selected_roles.read().contains(&rn);
                                            rsx! {
                                                button {
                                                    key: "add-role-{rn}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-2 py-0.5 rounded-full text-xs bg-blue-500/15 text-blue-600 dark:text-blue-400 border border-blue-500/40 cursor-pointer"
                                                    } else {
                                                        "px-2 py-0.5 rounded-full text-xs bg-muted/60 text-muted-foreground border border-border/60 cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        let mut cur = selected_roles.write();
                                                        if cur.contains(&rn) {
                                                            cur.retain(|x| x != &rn);
                                                        } else {
                                                            cur.push(rn.clone());
                                                        }
                                                    },
                                                    "{role.name}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }

                    div { class: "flex justify-end",
                        button {
                            r#type: "button",
                            disabled: picked_member.read().is_none() || *adding_member.read(),
                            class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                            onclick: {
                                let relay = relay_url.clone();
                                let gid = group_id.clone();
                                move |_| {
                                    let Some((pk, _)) = picked_member.peek().clone() else { return };
                                    let roles = selected_roles.peek().clone();
                                    let relay = relay.clone();
                                    let gid = gid.clone();
                                    let toast_c = toast;
                                    adding_member.set(true);
                                    spawn(async move {
                                        match add_user_to_group(&relay, &gid, &pk, roles).await {
                                            Ok(_) => {
                                                picked_member.set(None);
                                                selected_roles.set(Vec::new());
                                                toast_c.success(
                                                    "Member added".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                );
                                            }
                                            Err(err) => toast_c.error(
                                                err,
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            ),
                                        }
                                        adding_member.set(false);
                                    });
                                }
                            },
                            if *adding_member.read() { "Adding…" } else { "Add Member" }
                        }
                    }
                }
            }

            section { class: "bg-card border border-border/60 rounded-2xl p-4",
                GroupAdminManagement {
                    relay_url: relay_url.clone(),
                    group_id: group_id.clone(),
                    current_user: current_user.clone(),
                }
            }

            if can_delete {
                section { class: "bg-destructive/5 border border-destructive/30 rounded-2xl p-4 flex items-center justify-between gap-3",
                    div {
                        h3 { class: "text-sm font-semibold text-destructive", "Danger Zone" }
                        p { class: "text-xs text-muted-foreground", "Permanently delete this group on the host relay (NIP-29 kind:9008)." }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-destructive text-destructive-foreground text-xs font-medium hover:bg-destructive/90 transition cursor-pointer shrink-0",
                        onclick: move |_| show_delete_confirm.set(true),
                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Delete Group" }
                    }
                }
            }

            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: "Delete Group".to_string(),
                    message: "This publishes a NIP-29 kind:9008 deletion request to the host relay and removes the group from your list. This cannot be undone.".to_string(),
                    confirm_text: Some(if *deleting_group.read() {
                        "Deleting…".to_string()
                    } else {
                        "Delete Group".to_string()
                    }),
                    cancel_text: None,
                    on_confirm: {
                        let relay = relay_url.clone();
                        let gid = group_id.clone();
                        move |_| {
                            if *deleting_group.peek() {
                                return;
                            }
                            let relay = relay.clone();
                            let gid = gid.clone();
                            let toast_c = toast;
                            deleting_group.set(true);
                            spawn(async move {
                                match delete_group(&relay, &gid).await {
                                    Ok(_) => {
                                        let _ = remove_group_from_user_list(&relay, &gid).await;
                                        show_delete_confirm.set(false);
                                        toast_c.success(
                                            "Group deleted".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                        nav.push(crate::route_paths::groups());
                                    }
                                    Err(err) => {
                                        toast_c.error(
                                            err,
                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                        );
                                    }
                                }
                                deleting_group.set(false);
                            });
                        }
                    },
                    on_cancel: move |_| show_delete_confirm.set(false),
                }
            }
        }
    }
}

#[component]
fn StatusToggle(
    label: &'static str,
    description: &'static str,
    relay_url: String,
    group_id: String,
    field: &'static str,
    mut status_flags: Signal<(bool, bool, bool, bool)>,
    mut status_busy: Signal<bool>,
) -> Element {
    let toast = consume_toast();
    let (priv_now, closed_now, rest_now, hid_now) = *status_flags.read();
    let is_enabled = match field {
        "private" => priv_now,
        "closed" => closed_now,
        "restricted" => rest_now,
        "hidden" => hid_now,
        _ => false,
    };

    rsx! {
        button {
            r#type: "button",
            disabled: *status_busy.read(),
            class: if is_enabled {
                "text-left p-3 rounded-xl border border-blue-500/40 bg-blue-500/8 transition cursor-pointer disabled:opacity-50"
            } else {
                "text-left p-3 rounded-xl border border-border/60 bg-background hover:bg-accent/40 transition cursor-pointer disabled:opacity-50"
            },
            onclick: move |_| {
                if *status_busy.peek() {
                    return;
                }
                let relay = relay_url.clone();
                let gid = group_id.clone();
                // Always base the delta on the latest committed group state so
                // sequential toggles never clobber an earlier toggle.
                let (mut priv_v, mut closed_v, mut rest_v, mut hid_v) =
                    get_cached_group(&relay, &gid)
                        .map(|g| (g.is_private, g.is_closed, g.is_restricted, g.is_hidden))
                        .unwrap_or_else(|| *status_flags.peek());
                match field {
                    "private" => priv_v = !priv_v,
                    "closed" => closed_v = !closed_v,
                    "restricted" => rest_v = !rest_v,
                    "hidden" => hid_v = !hid_v,
                    _ => return,
                }
                let toast_c = toast;
                status_busy.set(true);
                spawn(async move {
                    match edit_group_status(&relay, &gid, priv_v, closed_v, rest_v, hid_v).await {
                        Ok(_) => {
                            status_flags.set((priv_v, closed_v, rest_v, hid_v));
                            toast_c.success(
                                format!("{label} updated"),
                                ToastOptions::new().duration(Duration::from_secs(2)),
                            );
                        }
                        Err(err) => toast_c.error(
                            err,
                            ToastOptions::new().duration(Duration::from_secs(3)),
                        ),
                    }
                    status_busy.set(false);
                });
            },
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold text-foreground", "{label}" }
                span {
                    class: if is_enabled {
                        "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-blue-500 text-white"
                    } else {
                        "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-muted text-muted-foreground"
                    },
                    if is_enabled { "On" } else { "Off" }
                }
            }
            p { class: "text-[11px] text-muted-foreground mt-1", "{description}" }
        }
    }
}
