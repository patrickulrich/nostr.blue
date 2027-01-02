//! Marmot Group Info, Moderation, Retention & Developer MLS Diagnostics page
//! (`/marmot/:group_id/info`).

use dioxus::prelude::*;
use nostr::prelude::PublicKey;
use nostrblue_core::hooks::{
    FileSpec, TypeaheadOptions, calculate_multi_hash, use_file_picker, use_mute_block_cache,
    use_profile_typeahead, use_stale_guard, use_unsaved_changes,
};
use nostrblue_core::lifecycle::{
    MARMOT_GROUPS, MARMOT_MESSAGES, MARMOT_PEER_PQ_ALERTS, MarmotPeerKpStatus, PeerKpAvailability,
    marmot_ui_port,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::entity_store::EntityStoreExt;
use nostrblue_core::stores::{auth_store, nostr_client, profiles, relay};
use nostrblue_icons::{
    AlertTriangleIcon, ArrowLeftIcon, BellIcon, CheckIcon, ClockIcon, CodeBracketIcon, CrownIcon,
    KeyIcon, LogOutIcon, PinIcon, PlusIcon, RotateCwIcon, SearchIcon, ShieldIcon, SpinnerIcon,
    TrashIcon, UploadIcon, UsersIcon, XIcon,
};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::{
    GroupLifecycle, MarmotDiagnosticsSnapshot, MarmotReinitReadiness,
};
use nostrblue_protocol::messaging_types::ChatNotificationMode;
use nostrblue_shared_ui::components::{
    ConfirmModal, Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle, UserAvatar,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use crate::MARMOT_CHUNK_SENTINEL;
use crate::components::group_avatar::MarmotGroupAvatar;
use crate::components::media_attachment::MarmotMediaAttachmentView;
use crate::components::message_index::{
    extract_imeta_attachments, format_retention_label, resolve_group_display_title,
    withholds_remote_fetches,
};

const AVATAR_SPEC: FileSpec = FileSpec {
    accept: "image/png,image/jpeg,image/webp,image/gif",
    max_bytes: 10 * 1024 * 1024,
};

const RETENTION_PRESETS: &[(u64, &str)] = &[
    (0, "Off"),
    (3_600, "1 hour"),
    (86_400, "24 hours"),
    (7 * 86_400, "7 days"),
    (30 * 86_400, "30 days"),
    (90 * 86_400, "90 days"),
];

#[component]
pub fn MarmotInfo(group_id: String) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let is_auth = auth.is_authenticated;
    let our_pk = auth.pubkey.clone().unwrap_or_default().to_ascii_lowercase();
    drop(auth);

    // Ensure engine initialization finishes on direct entry to `/marmot/:group_id/info`
    // ONLY when Marmot is opted in (`P0-9`).
    let marmot_opted_in = *nostrblue_core::lifecycle::MARMOT_OPTED_IN.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let mut init_settled = use_signal(|| false);
    let init_guard = use_stale_guard();
    use_effect(use_reactive(
        (&is_auth, &has_signer, &relays_applied, &marmot_opted_in),
        move |(authed, signer_ready, relays_ready, opted_in)| {
            if !authed || !signer_ready || !relays_ready || !opted_in {
                return;
            }
            let stamp = init_guard.bump();
            spawn(async move {
                if let Some(port) = marmot_ui_port() {
                    let _ = port.ensure_initialized().await;
                }
                if !init_guard.is_stale(stamp) {
                    init_settled.set(true);
                }
            });
        },
    ));

    let group_opt = MARMOT_GROUPS
        .read()
        .iter()
        .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(&group_id))
        .cloned();

    // Declare all hooks unconditionally before any early return so hook slot
    // order stays stable while `MARMOT_GROUPS` hydrates or switches groups.
    let (_, blocked_users_sig, _) = use_mute_block_cache();
    let blocked_users = blocked_users_sig.read().clone();
    let mut edit_name = use_signal(|| {
        group_opt
            .as_ref()
            .map(|g| g.name.clone())
            .unwrap_or_default()
    });
    let mut edit_desc = use_signal(|| {
        group_opt
            .as_ref()
            .map(|g| g.description.clone())
            .unwrap_or_default()
    });
    let mut edit_relays = use_signal(|| {
        group_opt
            .as_ref()
            .map(|g| g.relays.join(", "))
            .unwrap_or_default()
    });
    let mut edit_blossom = use_signal(|| {
        group_opt
            .as_ref()
            .map(|g| g.blossom_endpoints.join(", "))
            .unwrap_or_default()
    });
    let mut gallery_tab = use_signal(|| "media");
    let mut loaded_gid = use_signal(|| {
        group_opt
            .as_ref()
            .map(|g| g.mls_group_id_hex.clone())
            .unwrap_or_default()
    });
    let form_hash = use_memo(move || {
        calculate_multi_hash(&[
            edit_name.read().as_str(),
            edit_desc.read().as_str(),
            edit_relays.read().as_str(),
        ])
    });
    let unsaved = use_unsaved_changes(form_hash);

    let mut invite_input = use_signal(String::new);
    let mut invite_input_focused = use_signal(|| false);
    type InviteCandidateState = (String, Option<Result<MarmotPeerKpStatus, String>>);
    let mut invite_candidate: Signal<Option<InviteCandidateState>> = use_signal(|| None);
    let invite_kp_guard = use_stale_guard();
    let empty_invite_participants: Signal<Vec<PublicKey>> = use_signal(Vec::new);
    let invite_typeahead = use_profile_typeahead(
        invite_input,
        invite_input_focused,
        empty_invite_participants,
        TypeaheadOptions {
            limit: 6,
            ..Default::default()
        },
    );
    let mut busy = use_signal(|| false);

    // Disappearing timer sheet state (with shortening consequence confirmation)
    let mut show_timer_sheet = use_signal(|| false);
    let mut pending_ttl_secs: Signal<Option<u64>> = use_signal(|| None);

    // Developer MLS Diagnostics sheet (with stale guard against group switch)
    let mut show_diag_sheet = use_signal(|| false);
    let mut diag_snapshot: Signal<Option<MarmotDiagnosticsSnapshot>> = use_signal(|| None);
    let mut diag_loading = use_signal(|| false);
    let diag_stale = use_stale_guard();

    // Confirmation modals (Disband, PQ Upgrade, Admin Depletion, Remove Member, Leave, Delete Local)
    let mut show_disband_confirm = use_signal(|| false);
    let mut show_pq_upgrade_confirm = use_signal(|| false);
    let mut show_leave_confirm = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut pending_remove_member: Signal<Option<(String, String)>> = use_signal(|| None);
    let mut pending_demote_admins: Signal<Option<Vec<String>>> = use_signal(|| None);

    // Live Post-Quantum ReInit readiness (`get_reinit_readiness` / `request_reinit_key_packages`)
    let mut reinit_readiness: Signal<Option<MarmotReinitReadiness>> = use_signal(|| None);
    let mut reinit_loading = use_signal(|| false);
    let reinit_stale = use_stale_guard();

    let avatar_picker = use_file_picker();

    // Resync editable metadata fields on group switch, or on remote epoch update
    // ONLY when the user has no unsaved edits (never clobbering active typing).
    let sync_gid = group_opt
        .as_ref()
        .map(|g| g.mls_group_id_hex.clone())
        .unwrap_or_default();
    let sync_epoch = group_opt.as_ref().map(|g| g.epoch).unwrap_or(0);
    let sync_name = group_opt
        .as_ref()
        .map(|g| g.name.clone())
        .unwrap_or_default();
    let sync_desc = group_opt
        .as_ref()
        .map(|g| g.description.clone())
        .unwrap_or_default();
    let sync_relays = group_opt
        .as_ref()
        .map(|g| g.relays.join(", "))
        .unwrap_or_default();
    let sync_blossom = group_opt
        .as_ref()
        .map(|g| g.blossom_endpoints.join(", "))
        .unwrap_or_default();
    use_effect(use_reactive(
        (&sync_gid, &sync_epoch, &sync_name, &sync_desc, &sync_relays, &sync_blossom),
        move |(gid_now, _, name, desc, relays, blossom)| {
            let group_changed = *loaded_gid.peek() != gid_now;
            if group_changed || !*unsaved.is_dirty.peek() {
                loaded_gid.set(gid_now);
                let next_hash =
                    calculate_multi_hash(&[name.as_str(), desc.as_str(), relays.as_str()]);
                edit_name.set(name);
                edit_desc.set(desc);
                edit_relays.set(relays);
                edit_blossom.set(blossom);
                unsaved.mark_saved(next_hash);
            }
        },
    ));

    let Some(group) = group_opt else {
        let still_loading = is_auth && !*init_settled.read();
        return rsx! {
            div { class: "min-h-screen bg-background p-6 flex flex-col items-center justify-center gap-3",
                if still_loading {
                    SpinnerIcon { class: "w-7 h-7 animate-spin text-muted-foreground".to_string() }
                    p { class: "text-sm font-semibold text-foreground", "Loading group details…" }
                } else {
                    p { class: "text-sm font-semibold text-foreground", "Group not found" }
                    Link {
                        to: route_paths::marmot(),
                        class: "px-3.5 py-2 rounded-xl border border-border bg-card text-xs font-medium text-foreground",
                        "Back to Marmot"
                    }
                }
            }
        };
    };

    let gid = group.mls_group_id_hex.clone();
    let room_key = format!("mls:{}", gid.to_ascii_lowercase());
    let is_admin = !our_pk.is_empty()
        && group
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&our_pk));
    let is_last_admin = is_admin && group.admin_pubkeys.len() <= 1 && group.members.len() > 1;
    let is_solo = group.members.len() <= 1;
    let is_disbanded = group.lifecycle == GroupLifecycle::Disbanded || group.is_removed;
    let has_device_group = MARMOT_GROUPS.read().iter().any(|g| g.is_device_group);
    let on_avatar_picked = {
        let gid_avatar = gid.clone();
        move |res: Result<nostrblue_core::hooks::PickedFile, String>| match res {
            Ok(file) => {
                let mut busy = busy;
                let gid = gid_avatar.clone();
                let toast = toast;
                busy.set(true);
                spawn(async move {
                    if let Some(port) = marmot_ui_port() {
                        match port
                            .upload_and_set_group_avatar(gid, file.bytes, file.mime_type)
                            .await
                        {
                            Ok(_) => toast.success(
                                "Encrypted group avatar updated (0x8002)".to_string(),
                                ToastOptions::new(),
                            ),
                            Err(e) => toast.error(
                                format!("Avatar update failed: {e}"),
                                ToastOptions::new(),
                            ),
                        }
                    }
                    busy.set(false);
                });
            }
            Err(err) => {
                if !err.to_ascii_lowercase().contains("cancel") {
                    toast.error(err, ToastOptions::new());
                }
            }
        }
    };
    let on_avatar_picked_input = on_avatar_picked.clone();

    let notif_mode = marmot_ui_port()
        .map(|p| p.room_notification_mode(&room_key))
        .unwrap_or_default();
    let is_pinned = marmot_ui_port()
        .map(|p| p.is_room_pinned(&room_key))
        .unwrap_or(false);
    let is_archived = marmot_ui_port()
        .map(|p| p.is_room_archived(&room_key))
        .unwrap_or(false);

    let display_title = resolve_group_display_title(&group, &our_pk);
    let current_retention = group.retention_secs;

    rsx! {
        div { class: "min-h-screen bg-background text-foreground pb-12",
            // Sticky frosted header
            header { class: "sticky top-0 z-20 h-[calc(52px+var(--safe-area-top))] lg:h-[52px] pt-safe-top lg:pt-0 px-4 bg-background/85 backdrop-blur-md border-b border-border/70 flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: route_paths::marmot_group(&gid),
                        class: "p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "text-base font-bold truncate", "Group Info" }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                    onclick: {
                        let gid_diag = gid.clone();
                        move |_| {
                            show_diag_sheet.set(true);
                            diag_loading.set(true);
                            let stamp = diag_stale.bump();
                            let gid = gid_diag.clone();
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    let snap = port.get_group_diagnostics(gid).await.ok();
                                    if !diag_stale.is_stale(stamp) {
                                        diag_snapshot.set(snap);
                                    }
                                }
                                if !diag_stale.is_stale(stamp) {
                                    diag_loading.set(false);
                                }
                            });
                        }
                    },
                    CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                    "MLS Diagnostics"
                }
            }

            div { class: "max-w-2xl mx-auto px-4 py-5 space-y-5",
                // 1. Identity & 0x8002 Encrypted Avatar
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-4",
                    div { class: "flex items-center gap-4",
                        MarmotGroupAvatar {
                            group: group.clone(),
                            our_pubkey_hex: our_pk.clone(),
                            size_class: "w-16 h-16".to_string(),
                        }
                        div { class: "min-w-0 flex-1 space-y-1",
                            div { class: "flex items-center gap-2 flex-wrap",
                                h2 { class: "text-lg font-bold truncate", "{display_title}" }
                                if group.shows_post_quantum_badge() {
                                    span {
                                        title: "MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44",
                                        class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                                        ShieldIcon { class: "w-3 h-3".to_string() }
                                        "PQ 0x0020"
                                    }
                                } else if group.is_post_quantum {
                                    span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold",
                                        "0x0020 (Inactive)"
                                    }
                                } else {
                                    span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-semibold",
                                        "Classical 0x0001"
                                    }
                                }
                            }
                            p { class: "text-xs text-muted-foreground",
                                "{group.members.len()} members · Epoch {group.epoch}"
                            }
                            if is_admin && !is_disbanded {
                                input {
                                    r#type: "file",
                                    id: "{avatar_picker.input_id()}",
                                    accept: AVATAR_SPEC.accept,
                                    class: "hidden",
                                    onchange: move |_| avatar_picker.take_input(AVATAR_SPEC, on_avatar_picked_input.clone()),
                                }
                                div { class: "flex items-center gap-2 flex-wrap mt-1",
                                    button {
                                        r#type: "button",
                                        disabled: *busy.read(),
                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                        onclick: move |_| avatar_picker.pick(AVATAR_SPEC, on_avatar_picked.clone()),
                                        UploadIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Upload Encrypted Avatar (0x8002)"
                                    }
                                    if group.encrypted_avatar_hash_hex.is_some() || group.avatar_url.is_some() {
                                        button {
                                            r#type: "button",
                                            disabled: *busy.read(),
                                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-destructive/40 text-destructive hover:bg-destructive/10 text-xs font-medium disabled:opacity-50 cursor-pointer",
                                            onclick: {
                                                let gid_clear = gid.clone();
                                                move |_| {
                                                    if *busy.peek() {
                                                        return;
                                                    }
                                                    let gid = gid_clear.clone();
                                                    let toast = toast;
                                                    busy.set(true);
                                                    spawn(async move {
                                                        if let Some(port) = marmot_ui_port() {
                                                            match port.clear_group_avatar(gid).await {
                                                                Ok(_) => toast.success(
                                                                    "Group avatar cleared".to_string(),
                                                                    ToastOptions::new(),
                                                                ),
                                                                Err(e) => toast.error(
                                                                    format!("Clear avatar failed: {e}"),
                                                                    ToastOptions::new(),
                                                                ),
                                                            }
                                                        }
                                                        busy.set(false);
                                                    });
                                                }
                                            },
                                            TrashIcon { class: "w-3 h-3".to_string() }
                                            "Clear Avatar"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if is_admin && !is_disbanded {
                        div { class: "space-y-2.5 pt-2 border-t border-border/60",
                            input {
                                r#type: "text",
                                value: "{edit_name}",
                                placeholder: "Group name (leave empty for 1:1 peer title)",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground",
                                oninput: move |e| edit_name.set(e.value()),
                            }
                            textarea {
                                rows: "2",
                                value: "{edit_desc}",
                                placeholder: "Group description",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                oninput: move |e| edit_desc.set(e.value()),
                            }
                            div { class: "space-y-1",
                                label { class: "text-[11px] font-semibold text-muted-foreground block",
                                    "0x8004 Group Relays (comma-separated wss://)"
                                }
                                input {
                                    r#type: "text",
                                    value: "{edit_relays}",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                    oninput: move |e| edit_relays.set(e.value()),
                                }
                            }
                            div { class: "flex items-center gap-3 flex-wrap",
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 cursor-pointer",
                                    onclick: {
                                        let gid_save = gid.clone();
                                        move |_| {
                                            let gid = gid_save.clone();
                                            let name = edit_name.peek().trim().to_string();
                                            let desc = edit_desc.peek().trim().to_string();
                                            let relays: Vec<String> = edit_relays
                                                .peek()
                                                .split([',', '\n', ' '])
                                                .map(str::trim)
                                                .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"))
                                                .map(str::to_string)
                                                .collect();
                                            let saved_hash = *form_hash.peek();
                                            let toast = toast;
                                            busy.set(true);
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    match port
                                                        .update_group_metadata(
                                                            gid,
                                                            Some(name),
                                                            Some(desc),
                                                            (!relays.is_empty()).then_some(relays),
                                                        )
                                                        .await
                                                    {
                                                        Ok(_) => {
                                                            unsaved.mark_saved(saved_hash);
                                                            toast.success("Group settings saved".to_string(), ToastOptions::new());
                                                        }
                                                        Err(e) => toast.error(format!("Update failed: {e}"), ToastOptions::new()),
                                                    }
                                                }
                                                busy.set(false);
                                            });
                                        }
                                    },
                                    "Save Metadata & Relays"
                                }
                                if *unsaved.is_dirty.read() {
                                    span { class: "text-[11px] font-medium text-amber-600 dark:text-amber-400",
                                        "Unsaved changes"
                                    }
                                }
                            }
                        }
                    }

                    // Per-group 0x800b Encrypted Media Blossom Servers
                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        span { class: "text-[11px] font-semibold text-muted-foreground block",
                            "0x800b Group Blossom Servers (Encrypted Media)"
                        }
                        if is_admin && !is_disbanded {
                            div { class: "flex items-center gap-2",
                                input {
                                    r#type: "text",
                                    value: "{edit_blossom}",
                                    placeholder: "https://blossom.example.com, https://cdn.example.org",
                                    class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                    oninput: move |e| edit_blossom.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground disabled:opacity-50 cursor-pointer shrink-0",
                                    onclick: {
                                        let gid_blossom = gid.clone();
                                        move |_| {
                                            let gid = gid_blossom.clone();
                                            let endpoints: Vec<String> = edit_blossom
                                                .peek()
                                                .split([',', '\n', ' '])
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(str::to_string)
                                                .collect();
                                            let toast = toast;
                                            busy.set(true);
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    match port
                                                        .update_group_blossom_endpoints(gid, endpoints)
                                                        .await
                                                    {
                                                        Ok(_) => toast.success(
                                                            "Group Blossom servers updated (0x800b)".to_string(),
                                                            ToastOptions::new(),
                                                        ),
                                                        Err(e) => toast.error(
                                                            format!("Blossom update failed: {e}"),
                                                            ToastOptions::new(),
                                                        ),
                                                    }
                                                }
                                                busy.set(false);
                                            });
                                        }
                                    },
                                    "Save Blossom"
                                }
                            }
                        } else if group.blossom_endpoints.is_empty() {
                            p { class: "text-[11px] text-muted-foreground",
                                "Using each member's configured Blossom servers."
                            }
                        } else {
                            div { class: "space-y-1",
                                for ep in group.blossom_endpoints.clone() {
                                    code {
                                        key: "blos-{ep}",
                                        class: "block font-mono text-[11px] px-2.5 py-1.5 rounded-lg bg-muted/40 border border-border/50 truncate text-foreground",
                                        "{ep}"
                                    }
                                }
                            }
                        }
                    }

                    // Live Group Relay Health (`RELAY_HEALTH`-backed, zero client.relays() polling)
                    if !group.relays.is_empty() {
                        {
                            let relay_statuses = marmot_ui_port()
                                .map(|p| p.group_relay_health(&group.relays))
                                .unwrap_or_default();
                            rsx! {
                                div { class: "pt-3 border-t border-border/60 space-y-1.5",
                                    span { class: "text-[11px] font-semibold text-muted-foreground block",
                                        "Group Relay Health ({relay_statuses.len()})"
                                    }
                                    div { class: "space-y-1",
                                        for rs in relay_statuses {
                                            div {
                                                key: "rh-{rs.url}",
                                                class: "flex items-center justify-between gap-2 text-[11px] px-2.5 py-1.5 rounded-lg bg-muted/40 border border-border/50",
                                                code { class: "font-mono truncate text-foreground", "{rs.url}" }
                                                if rs.connected {
                                                    span { class: "inline-flex items-center gap-1 text-[10px] font-semibold text-emerald-600 dark:text-emerald-400 shrink-0",
                                                        span { class: "w-1.5 h-1.5 rounded-full bg-emerald-500" }
                                                        "Connected"
                                                    }
                                                } else if rs.consecutive_failures > 0 || rs.quarantine_count > 0 {
                                                    span { class: "inline-flex items-center gap-1 text-[10px] font-semibold text-destructive shrink-0",
                                                        span { class: "w-1.5 h-1.5 rounded-full bg-destructive" }
                                                        "Degraded ({rs.consecutive_failures})"
                                                    }
                                                } else {
                                                    span { class: "inline-flex items-center gap-1 text-[10px] font-medium text-amber-600 dark:text-amber-400 shrink-0",
                                                        span { class: "w-1.5 h-1.5 rounded-full bg-amber-500" }
                                                        "Standby"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // 2. Disappearing Timer, Notifications, Pin & Archive
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                    div { class: "flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2",
                            ClockIcon { class: "w-4 h-4 text-primary".to_string() }
                            div {
                                p { class: "text-sm font-semibold", "Disappearing Messages (0x8005)" }
                                p { class: "text-xs text-muted-foreground",
                                    "Current timer: {format_retention_label(current_retention)}"
                                }
                            }
                        }
                        if is_admin && !is_disbanded {
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium cursor-pointer",
                                onclick: move |_| {
                                    pending_ttl_secs.set(None);
                                    show_timer_sheet.set(true);
                                },
                                "Change Timer"
                            }
                        }
                    }

                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        div { class: "flex items-center gap-2 text-xs font-semibold text-foreground",
                            BellIcon { class: "w-4 h-4 text-primary".to_string() }
                            span { "Notifications for this chat" }
                        }
                        div { class: "grid grid-cols-3 gap-1.5",
                            for mode_opt in [
                                ChatNotificationMode::All,
                                ChatNotificationMode::MentionsOnly,
                                ChatNotificationMode::Muted,
                            ] {
                                {
                                    let active = notif_mode == mode_opt;
                                    let rk = room_key.clone();
                                    rsx! {
                                        button {
                                            key: "notif-{mode_opt.as_str()}",
                                            r#type: "button",
                                            class: if active {
                                                "py-1.5 px-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                            } else {
                                                "py-1.5 px-2 rounded-xl bg-muted/60 text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if let Some(port) = marmot_ui_port() {
                                                    port.set_room_notification_mode(&rk, mode_opt);
                                                }
                                            },
                                            "{mode_opt.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 pt-2 border-t border-border/60",
                        button {
                            r#type: "button",
                            class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium cursor-pointer",
                            onclick: {
                                let rk = room_key.clone();
                                move |_| {
                                    if let Some(port) = marmot_ui_port() {
                                        port.toggle_pin_room(&rk);
                                    }
                                }
                            },
                            PinIcon { class: "w-3.5 h-3.5".to_string() }
                            if is_pinned { "Unpin Chat" } else { "Pin Chat" }
                        }
                        button {
                            r#type: "button",
                            class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium cursor-pointer",
                            onclick: {
                                let rk = room_key.clone();
                                move |_| {
                                    if let Some(port) = marmot_ui_port() {
                                        port.toggle_archive_room(&rk);
                                    }
                                }
                            },
                            if is_archived { "Unarchive" } else { "Archive" }
                        }
                    }
                }

                // 2b. Shared Encrypted Media & Files Gallery
                {
                    let all_group_msgs = MARMOT_MESSAGES
                        .resolve()
                        .get_tracked(&gid)
                        .unwrap_or_default();
                    let info_withhold = withholds_remote_fetches(
                        &group,
                        &our_pk,
                        None,
                        blocked_users.as_deref(),
                        is_auth,
                    );
                    let mut shared_media: Vec<nostrblue_protocol::marmot_media::MarmotMediaAttachment> = Vec::new();
                    let mut shared_files: Vec<nostrblue_protocol::marmot_media::MarmotMediaAttachment> = Vec::new();
                    for msg in all_group_msgs.iter().rev() {
                        if msg.invalidated || msg.is_content_scrubbed() {
                            continue;
                        }
                        for att in extract_imeta_attachments(&msg.tags) {
                            let is_media = att.media_type.starts_with("image/")
                                || att.media_type.starts_with("video/")
                                || att.media_type.starts_with("audio/");
                            if is_media {
                                if shared_media.len() < 36 {
                                    shared_media.push(att);
                                }
                            } else if shared_files.len() < 36 {
                                shared_files.push(att);
                            }
                        }
                    }
                    let active_tab = *gallery_tab.read();
                    let has_any = !shared_media.is_empty() || !shared_files.is_empty();
                    rsx! {
                        if has_any {
                            section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-sm font-semibold text-foreground",
                                        "Shared Media & Files"
                                    }
                                    div { class: "inline-flex items-center gap-1 p-0.5 rounded-xl bg-muted/60",
                                        button {
                                            r#type: "button",
                                            class: if active_tab == "media" {
                                                "px-2.5 py-1 rounded-lg bg-background text-foreground text-[11px] font-semibold shadow-xs cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-lg text-muted-foreground hover:text-foreground text-[11px] font-medium cursor-pointer"
                                            },
                                            onclick: move |_| gallery_tab.set("media"),
                                            "Media ({shared_media.len()})"
                                        }
                                        button {
                                            r#type: "button",
                                            class: if active_tab == "files" {
                                                "px-2.5 py-1 rounded-lg bg-background text-foreground text-[11px] font-semibold shadow-xs cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-lg text-muted-foreground hover:text-foreground text-[11px] font-medium cursor-pointer"
                                            },
                                            onclick: move |_| gallery_tab.set("files"),
                                            "Files ({shared_files.len()})"
                                        }
                                    }
                                }
                                if active_tab == "media" {
                                    if shared_media.is_empty() {
                                        p { class: "text-xs text-muted-foreground", "No encrypted media shared in this chat yet." }
                                    } else {
                                        div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2",
                                            for att in shared_media {
                                                MarmotMediaAttachmentView {
                                                    key: "gal-m-{att.ciphertext_sha256}",
                                                    group_id: gid.clone(),
                                                    attachment: att,
                                                    auto_decrypt: false,
                                                    withhold_remote: info_withhold,
                                                }
                                            }
                                        }
                                    }
                                } else if shared_files.is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No encrypted files shared in this chat yet." }
                                } else {
                                    div { class: "space-y-2",
                                        for att in shared_files {
                                            MarmotMediaAttachmentView {
                                                key: "gal-f-{att.ciphertext_sha256}",
                                                group_id: gid.clone(),
                                                attachment: att,
                                                auto_decrypt: false,
                                                withhold_remote: info_withhold,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // 3. Members, Multi-Device Counts & Admin Controls
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                    div { class: "flex items-center justify-between",
                        div { class: "flex items-center gap-2 text-sm font-semibold",
                            UsersIcon { class: "w-4 h-4 text-primary".to_string() }
                            span { "Members ({group.members.len()})" }
                        }
                    }
                    if is_admin && !is_disbanded {
                        {
                            let members_for_picker = group.members.clone();
                            let members_for_check = group.members.clone();
                            let select_invite_peer = move |hex_raw: String| {
                                let hex = hex_raw.trim().to_ascii_lowercase();
                                if members_for_check.iter().any(|m| m.eq_ignore_ascii_case(&hex)) {
                                    toast.info(
                                        "User is already a member of this group".to_string(),
                                        ToastOptions::new(),
                                    );
                                    invite_input.set(String::new());
                                    return;
                                }
                                invite_input.set(String::new());
                                invite_input_focused.set(false);
                                invite_candidate.set(Some((hex.clone(), None)));
                                let stamp = invite_kp_guard.bump();
                                spawn(async move {
                                    let Some(port) = marmot_ui_port() else {
                                        return;
                                    };
                                    let res = port.fetch_peer_kp_status(hex.clone()).await;
                                    if !invite_kp_guard.is_stale(stamp) {
                                        invite_candidate.set(Some((hex, Some(res))));
                                    }
                                });
                            };
                            let ta_results = invite_typeahead.results();
                            let show_ta = *invite_input_focused.read()
                                && !invite_input.read().trim().is_empty()
                                && !ta_results.is_empty();
                            let candidate_snap = invite_candidate.read().clone();
                            let group_requires_pq = group.is_post_quantum;
                            let gid_add = gid.clone();
                            rsx! {
                                div { class: "space-y-2 relative",
                                    div { class: "flex items-center gap-2",
                                        div { class: "relative flex-1",
                                            SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                            input {
                                                r#type: "text",
                                                value: "{invite_input}",
                                                placeholder: "Search contacts or paste npub1… / hex",
                                                class: "w-full pl-8 pr-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                onfocus: move |_| invite_input_focused.set(true),
                                                oninput: move |e| invite_input.set(e.value()),
                                                onkeydown: {
                                                    let mut pick_enter = select_invite_peer.clone();
                                                    move |e: KeyboardEvent| {
                                                        if e.key() == Key::Enter {
                                                            e.prevent_default();
                                                            let raw = invite_input.peek().trim().to_string();
                                                            if let Ok(pk) = PublicKey::parse(&raw) {
                                                                pick_enter(pk.to_hex());
                                                            }
                                                        }
                                                    }
                                                },
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *busy.read() || invite_input.read().trim().is_empty(),
                                            class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground disabled:opacity-50 cursor-pointer shrink-0",
                                            onclick: {
                                                let mut pick_btn = select_invite_peer.clone();
                                                move |_| {
                                                    let raw = invite_input.peek().trim().to_string();
                                                    if let Ok(pk) = PublicKey::parse(&raw) {
                                                        pick_btn(pk.to_hex());
                                                    } else {
                                                        toast.error(
                                                            "Pick a contact from search or paste a valid npub1… / 64-char hex pubkey".to_string(),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                }
                                            },
                                            SearchIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Check KP"
                                        }
                                    }

                                    if show_ta {
                                        div { class: "rounded-xl border border-border bg-card shadow-lg divide-y divide-border/50 max-h-56 overflow-y-auto scrollbar-styled",
                                            for hit in ta_results.iter() {
                                                {
                                                    let hit_hex = hit.pubkey.to_hex();
                                                    let already_member = members_for_picker
                                                        .iter()
                                                        .any(|m| m.eq_ignore_ascii_case(&hit_hex));
                                                    let hit_name = hit.get_display_name();
                                                    let hit_pic = hit.picture.clone();
                                                    let hit_nip05 = hit.nip05.clone();
                                                    let mut pick_hit = select_invite_peer.clone();
                                                    rsx! {
                                                        button {
                                                            key: "info-ta-{hit_hex}",
                                                            r#type: "button",
                                                            disabled: already_member,
                                                            class: "w-full px-3 py-2 flex items-center gap-2.5 text-left hover:bg-accent transition cursor-pointer disabled:opacity-50 disabled:cursor-default",
                                                            onclick: move |_| pick_hit(hit_hex.clone()),
                                                            UserAvatar {
                                                                picture: hit_pic,
                                                                name: hit_name.clone(),
                                                                class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                                author_pubkey: Some(hit.pubkey.to_hex()),
                                                            }
                                                            div { class: "flex-1 min-w-0",
                                                                p { class: "text-xs font-semibold text-foreground truncate", "{hit_name}" }
                                                                if let Some(ref n05) = hit_nip05 {
                                                                    p { class: "text-[11px] text-muted-foreground truncate", "{n05}" }
                                                                } else {
                                                                    p { class: "text-[11px] font-mono text-muted-foreground truncate", "{truncate_pubkey(&hit.pubkey.to_hex())}" }
                                                                }
                                                            }
                                                            if already_member {
                                                                span { class: "text-[10px] text-muted-foreground shrink-0", "Member" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some((cand_pk, cand_status)) = candidate_snap {
                                        {
                                            let prof = profiles::get_cached_profile_tracked(&cand_pk);
                                            let cand_name = prof
                                                .as_ref()
                                                .map(|p| p.get_display_name())
                                                .unwrap_or_else(|| truncate_pubkey(&cand_pk));
                                            let cand_pic = prof.as_ref().and_then(|p| p.picture.clone());
                                            let kp_compatible = match &cand_status {
                                                Some(Ok(st)) => {
                                                    st.valid_count > 0
                                                        && st.availability == PeerKpAvailability::Ready
                                                        && (!group_requires_pq || st.has_post_quantum)
                                                }
                                                _ => false,
                                            };
                                            let cand_pk_inv = cand_pk.clone();
                                            let gid_inv = gid_add.clone();
                                            rsx! {
                                                div { class: "p-3 rounded-xl border border-border bg-background flex items-center justify-between gap-2.5",
                                                    div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                                                        UserAvatar {
                                                            picture: cand_pic,
                                                            name: cand_name.clone(),
                                                            class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                            author_pubkey: Some(cand_pk.clone()),
                                                        }
                                                        div { class: "min-w-0 flex-1 space-y-0.5",
                                                            p { class: "text-xs font-semibold text-foreground truncate", "{cand_name}" }
                                                            match &cand_status {
                                                                None => rsx! {
                                                                    p { class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground",
                                                                        SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                                                                        "Checking Marmot KeyPackages…"
                                                                    }
                                                                },
                                                                Some(Ok(st)) if st.valid_count > 0 && st.availability == PeerKpAvailability::Ready => {
                                                                    if group_requires_pq && !st.has_post_quantum {
                                                                        rsx! {
                                                                            p { class: "inline-flex items-center gap-1 text-[11px] text-amber-700 dark:text-amber-300",
                                                                                AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                                "Classical KeyPackage only — this PQ 0x0020 group requires PQ KeyPackages"
                                                                            }
                                                                        }
                                                                    } else {
                                                                        rsx! {
                                                                            p { class: "inline-flex items-center gap-1 text-[11px] text-emerald-600 dark:text-emerald-400 font-medium",
                                                                                CheckIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                                if st.has_post_quantum {
                                                                                    "PQ + Classical KeyPackages ready ({st.device_count} device(s))"
                                                                                } else {
                                                                                    "Classical KeyPackage ready ({st.device_count} device(s))"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                                Some(Ok(st)) => rsx! {
                                                                    p { class: "inline-flex items-center gap-1 text-[11px] text-amber-700 dark:text-amber-300",
                                                                        AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                        match st.availability {
                                                                            PeerKpAvailability::NotFound => "No Marmot KeyPackages published yet",
                                                                            PeerKpAvailability::ObsoleteOnly => "Only legacy/obsolete KeyPackages found",
                                                                            PeerKpAvailability::Incompatible => "Incompatible KeyPackages found",
                                                                            PeerKpAvailability::LookupIncomplete => "Relay lookup incomplete — retry",
                                                                            PeerKpAvailability::Ready => "KeyPackage unavailable",
                                                                        }
                                                                    }
                                                                },
                                                                Some(Err(err)) => rsx! {
                                                                    p { class: "text-[11px] text-destructive break-words", "KP check failed: {err}" }
                                                                },
                                                            }
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1.5 shrink-0",
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read() || !kp_compatible,
                                                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                let gid = gid_inv.clone();
                                                                let pk = cand_pk_inv.clone();
                                                                let toast = toast;
                                                                busy.set(true);
                                                                spawn(async move {
                                                                    if let Some(port) = marmot_ui_port() {
                                                                        match port.add_members(gid, vec![pk]).await {
                                                                            Ok(_) => {
                                                                                invite_candidate.set(None);
                                                                                toast.success("Member invited".to_string(), ToastOptions::new());
                                                                            }
                                                                            Err(e) => toast.error(format!("Invite failed: {e}"), ToastOptions::new()),
                                                                        }
                                                                    }
                                                                    busy.set(false);
                                                                });
                                                            },
                                                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "Invite"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Clear candidate",
                                                            class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                                                            onclick: move |_| {
                                                                invite_kp_guard.bump();
                                                                invite_candidate.set(None);
                                                            },
                                                            XIcon { class: "w-3.5 h-3.5".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "divide-y divide-border/50",
                        for member_pk in group.members.clone() {
                            {
                                let member_withhold = withholds_remote_fetches(
                                    &group,
                                    &our_pk,
                                    Some(&member_pk),
                                    blocked_users.as_deref(),
                                    is_auth,
                                );
                                let prof = profiles::get_cached_profile_tracked(&member_pk);
                                let name = prof
                                    .as_ref()
                                    .map(|p| p.get_display_name())
                                    .unwrap_or_else(|| truncate_pubkey(&member_pk));
                                let pic = if member_withhold {
                                    None
                                } else {
                                    prof.as_ref().and_then(|p| p.picture.clone())
                                };
                                let member_is_admin = group
                                    .admin_pubkeys
                                    .iter()
                                    .any(|a| a.eq_ignore_ascii_case(&member_pk));
                                let is_self = member_pk.eq_ignore_ascii_case(&our_pk);
                                let dev_count = group
                                    .member_device_counts
                                    .iter()
                                    .find(|(p, _)| p.eq_ignore_ascii_case(&member_pk))
                                    .map(|(_, c)| *c)
                                    .unwrap_or(1);
                                let admins_now = group.admin_pubkeys.clone();
                                let admins_self = group.admin_pubkeys.clone();
                                let gid_role = gid.clone();
                                let gid_self_step = gid.clone();
                                let pk_role = member_pk.clone();
                                let pk_rm = member_pk.clone();
                                let name_rm = name.clone();
                                let pk_self = member_pk.clone();
                                rsx! {
                                    div {
                                        key: "mem-{member_pk}",
                                        class: "py-2.5 flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            UserAvatar {
                                                picture: pic,
                                                name: name.clone(),
                                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                author_pubkey: (!member_withhold).then(|| member_pk.clone()),
                                            }
                                            div { class: "min-w-0",
                                                div { class: "flex items-center gap-1.5",
                                                    span { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                                                    if is_self {
                                                        span { class: "text-[10px] text-muted-foreground", "(you)" }
                                                    }
                                                    if member_is_admin {
                                                        span { class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[10px] font-semibold",
                                                            CrownIcon { class: "w-2.5 h-2.5".to_string() }
                                                            "Admin"
                                                        }
                                                    }
                                                }
                                                span { class: "text-[11px] text-muted-foreground",
                                                    "{dev_count} "
                                                    if dev_count == 1 { "device" } else { "devices" }
                                                }
                                            }
                                        }
                                        if is_admin && is_self && !is_disbanded && group.members.len() > 1 {
                                            button {
                                                r#type: "button",
                                                disabled: *busy.read(),
                                                class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer shrink-0",
                                                onclick: move |_| {
                                                    let mut next_admins = admins_self.clone();
                                                    next_admins.retain(|a| !a.eq_ignore_ascii_case(&pk_self));
                                                    if next_admins.is_empty() {
                                                        pending_demote_admins.set(Some(next_admins));
                                                        return;
                                                    }
                                                    let gid = gid_self_step.clone();
                                                    let toast = toast;
                                                    busy.set(true);
                                                    spawn(async move {
                                                        if let Some(port) = marmot_ui_port() {
                                                            match port.set_admin_pubkeys(gid, next_admins).await {
                                                                Ok(_) => toast.success("Stepped down from admin".to_string(), ToastOptions::new()),
                                                                Err(e) => toast.error(format!("Step down failed: {e}"), ToastOptions::new()),
                                                            }
                                                        }
                                                        busy.set(false);
                                                    });
                                                },
                                                "Step Down"
                                            }
                                        }
                                        if is_admin && !is_self && !is_disbanded {
                                            div { class: "flex items-center gap-1 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    disabled: *busy.read(),
                                                    class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium cursor-pointer",
                                                    onclick: move |_| {
                                                        let mut next_admins = admins_now.clone();
                                                        if member_is_admin {
                                                            next_admins.retain(|a| !a.eq_ignore_ascii_case(&pk_role));
                                                            if next_admins.is_empty() {
                                                                pending_demote_admins.set(Some(next_admins));
                                                                return;
                                                            }
                                                        } else {
                                                            next_admins.push(pk_role.clone());
                                                        }
                                                        let gid = gid_role.clone();
                                                        let toast = toast;
                                                        busy.set(true);
                                                        spawn(async move {
                                                            if let Some(port) = marmot_ui_port() {
                                                                match port.set_admin_pubkeys(gid, next_admins).await {
                                                                    Ok(_) => toast.success("Admin list updated".to_string(), ToastOptions::new()),
                                                                    Err(e) => toast.error(format!("Role change failed: {e}"), ToastOptions::new()),
                                                                }
                                                            }
                                                            busy.set(false);
                                                        });
                                                    },
                                                    if member_is_admin { "Demote" } else { "Make Admin" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *busy.read(),
                                                    class: "p-1.5 rounded-lg hover:bg-destructive/15 text-muted-foreground hover:text-destructive cursor-pointer",
                                                    title: "Remove member",
                                                    onclick: move |_| {
                                                        pending_remove_member.set(Some((pk_rm.clone(), name_rm.clone())));
                                                    },
                                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // 4. Security & Danger Zone (PCS Rotation, Leave, Disband, Solo Delete)
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                    div { class: "flex items-center gap-2 text-sm font-semibold",
                        KeyIcon { class: "w-4 h-4 text-primary".to_string() }
                        span { "Security & Membership" }
                    }
                    if let Some(ref successor_id) = group.reinit_successor_group_id_hex {
                        div { class: "rounded-xl bg-emerald-500/12 border border-emerald-500/30 p-3 flex items-center justify-between gap-2 text-xs text-emerald-700 dark:text-emerald-300",
                            div { class: "flex items-center gap-2 min-w-0",
                                ShieldIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "This group has been upgraded to Post-Quantum (0x0020)." }
                            }
                            Link {
                                to: route_paths::marmot_group(successor_id),
                                class: "px-3 py-1.5 rounded-lg bg-emerald-600 text-white font-semibold shrink-0",
                                "Open Upgraded Chat"
                            }
                        }
                    }

                    if let Some(ref reason) = group.quarantined_reason {
                        div { class: "rounded-xl bg-amber-500/12 border border-amber-500/30 p-3 flex items-center justify-between gap-2 text-xs text-amber-700 dark:text-amber-300",
                            div { class: "flex items-center gap-2 min-w-0",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "Group quarantined: {reason}" }
                            }
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "px-3 py-1.5 rounded-lg bg-amber-600 text-white font-semibold shrink-0 disabled:opacity-50 cursor-pointer",
                                onclick: {
                                    let gid_retry = gid.clone();
                                    move |_| {
                                        let gid = gid_retry.clone();
                                        let toast = toast;
                                        busy.set(true);
                                        spawn(async move {
                                            if let Some(port) = marmot_ui_port() {
                                                match port.retry_group_hydration(gid).await {
                                                    Ok(()) => toast.success("Group hydration recovered".to_string(), ToastOptions::new()),
                                                    Err(e) => toast.error(format!("Retry failed: {e}"), ToastOptions::new()),
                                                }
                                            }
                                            busy.set(false);
                                        });
                                    }
                                },
                                "Retry Hydration"
                            }
                        }
                    }

                    // Per-group Peer `0x8011` Post-Quantum Identity Key Alerts
                    {
                        let group_pq_alerts: Vec<_> = MARMOT_PEER_PQ_ALERTS
                            .read()
                            .iter()
                            .filter(|a| {
                                a.group_id_hex
                                    .as_deref()
                                    .is_some_and(|g| g.eq_ignore_ascii_case(&gid))
                            })
                            .cloned()
                            .collect();
                        rsx! {
                            if !group_pq_alerts.is_empty() {
                                div { class: "rounded-xl bg-amber-500/12 border border-amber-500/30 p-3 space-y-2 text-xs",
                                    div { class: "flex items-center gap-2 font-semibold text-amber-700 dark:text-amber-300",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "Peer Post-Quantum Identity Key Changed (0x8011)" }
                                    }
                                    for (idx, alert) in group_pq_alerts.into_iter().enumerate() {
                                        {
                                            let acc = alert.account_id_hex.clone();
                                            let obs = alert.observed_pq_key_hash_hex.clone();
                                            let acc_c = acc.clone();
                                            let obs_c = obs.clone();
                                            let acc_d = acc.clone();
                                            let obs_d = obs.clone();
                                            rsx! {
                                                div {
                                                    key: "info-pq-alert-{idx}-{acc}",
                                                    class: "rounded-lg bg-background/80 border border-border/60 p-2 flex items-center justify-between gap-2 flex-wrap",
                                                    span { class: "text-[11px] text-foreground",
                                                        "{truncate_pubkey(&acc)} · "
                                                        if obs.is_some() { "New 0x8011 key" } else { "Missing 0x8011 key" }
                                                    }
                                                    div { class: "flex items-center gap-1.5",
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read(),
                                                            class: "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-[11px] font-semibold disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                if *busy.peek() {
                                                                    return;
                                                                }
                                                                let acc = acc_c.clone();
                                                                let obs = obs_c.clone();
                                                                let toast = toast;
                                                                busy.set(true);
                                                                spawn(async move {
                                                                    if let Some(port) = marmot_ui_port() {
                                                                        match port.confirm_peer_pq_key(acc, obs).await {
                                                                            Ok(()) => toast.success("Peer key confirmed".to_string(), ToastOptions::new()),
                                                                            Err(e) => toast.error(format!("Confirm failed: {e}"), ToastOptions::new()),
                                                                        }
                                                                    }
                                                                    busy.set(false);
                                                                });
                                                            },
                                                            "Confirm Key"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: *busy.read(),
                                                            class: "px-2.5 py-1 rounded-lg border border-border bg-card text-[11px] font-medium text-muted-foreground hover:text-foreground disabled:opacity-50 cursor-pointer",
                                                            onclick: move |_| {
                                                                if *busy.peek() {
                                                                    return;
                                                                }
                                                                let acc = acc_d.clone();
                                                                let obs = obs_d.clone();
                                                                let toast = toast;
                                                                busy.set(true);
                                                                spawn(async move {
                                                                    if let Some(port) = marmot_ui_port() {
                                                                        match port.dismiss_peer_pq_key_alert(acc, obs).await {
                                                                            Ok(()) => toast.info("Alert dismissed".to_string(), ToastOptions::new()),
                                                                            Err(e) => toast.error(format!("Dismiss failed: {e}"), ToastOptions::new()),
                                                                        }
                                                                    }
                                                                    busy.set(false);
                                                                });
                                                            },
                                                            "Dismiss"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !is_disbanded && is_admin && !group.is_post_quantum && group.reinit_successor_group_id_hex.is_none() {
                        div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/5 p-3 space-y-2",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-xs font-semibold text-foreground",
                                    "Post-Quantum ReInit Readiness (0x0020)"
                                }
                                button {
                                    r#type: "button",
                                    disabled: *reinit_loading.read() || *busy.read(),
                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground disabled:opacity-50 cursor-pointer",
                                    onclick: {
                                        let gid_rd = gid.clone();
                                        move |_| {
                                            let stamp = reinit_stale.bump();
                                            reinit_loading.set(true);
                                            let gid = gid_rd.clone();
                                            let toast = toast;
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    match port.get_reinit_readiness(gid).await {
                                                        Ok(rd) => {
                                                            if !reinit_stale.is_stale(stamp) {
                                                                reinit_readiness.set(Some(rd));
                                                            }
                                                        }
                                                        Err(e) => toast.error(
                                                            format!("Readiness check failed: {e}"),
                                                            ToastOptions::new(),
                                                        ),
                                                    }
                                                }
                                                if !reinit_stale.is_stale(stamp) {
                                                    reinit_loading.set(false);
                                                }
                                            });
                                        }
                                    },
                                    if *reinit_loading.read() { "Checking…" } else { "Check Readiness" }
                                }
                            }
                            if let Some(ref rd) = *reinit_readiness.read() {
                                div { class: "text-[11px] text-muted-foreground space-y-0.5",
                                    p {
                                        "Capabilities: {rd.capability_ready_leaves}/{rd.total_leaves} leaves · Offers (kind 463): {rd.offer_ready_leaves}/{rd.offer_required_leaves}"
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2 flex-wrap",
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 cursor-pointer",
                                    onclick: {
                                        let gid_req = gid.clone();
                                        move |_| {
                                            if *busy.peek() {
                                                return;
                                            }
                                            let gid = gid_req.clone();
                                            let toast = toast;
                                            busy.set(true);
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    match port.request_reinit_key_packages(gid.clone()).await {
                                                        Ok(()) => {
                                                            toast.success(
                                                                "Requested 0x0020 PQ keys from members (kind 462)".to_string(),
                                                                ToastOptions::new(),
                                                            );
                                                            if let Ok(rd) = port.get_reinit_readiness(gid).await {
                                                                reinit_readiness.set(Some(rd));
                                                            }
                                                        }
                                                        Err(e) => toast.error(
                                                            format!("Key request failed: {e}"),
                                                            ToastOptions::new(),
                                                        ),
                                                    }
                                                }
                                                busy.set(false);
                                            });
                                        }
                                    },
                                    "Request PQ Keys (462)"
                                }
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "flex-1 inline-flex items-center justify-center gap-2 py-2 px-3 rounded-xl bg-emerald-600 text-white hover:opacity-90 text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                    onclick: move |_| show_pq_upgrade_confirm.set(true),
                                    ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Upgrade to PQ (0x0020)"
                                }
                            }
                        }
                    }

                    if !is_disbanded && !group.is_device_group && has_device_group {
                        button {
                            r#type: "button",
                            disabled: *busy.read(),
                            class: "w-full inline-flex items-center justify-center gap-2 py-2 px-3 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground disabled:opacity-50 cursor-pointer",
                            onclick: {
                                let gid_sync = gid.clone();
                                move |_| {
                                    let gid = gid_sync.clone();
                                    let toast = toast;
                                    busy.set(true);
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            match port.sync_own_devices_into_chat(gid).await {
                                                Ok(_) => toast.success(
                                                    "Synced linked devices into this chat".to_string(),
                                                    ToastOptions::new(),
                                                ),
                                                Err(e) => toast.error(
                                                    format!("Device sync failed: {e}"),
                                                    ToastOptions::new(),
                                                ),
                                            }
                                        }
                                        busy.set(false);
                                    });
                                }
                            },
                            UsersIcon { class: "w-3.5 h-3.5".to_string() }
                            "Sync My Linked Devices to Chat"
                        }
                    }

                    if !is_disbanded {
                        button {
                            r#type: "button",
                            disabled: *busy.read(),
                            class: "w-full inline-flex items-center justify-center gap-2 py-2 px-3 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                            onclick: {
                                let gid_rot = gid.clone();
                                move |_| {
                                    let gid = gid_rot.clone();
                                    let toast = toast;
                                    busy.set(true);
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            match port.rotate_group_keys(gid).await {
                                                Ok(s) => toast.success(
                                                    format!("Rotated MLS epoch to {}", s.epoch),
                                                    ToastOptions::new(),
                                                ),
                                                Err(e) => toast.error(format!("Key rotation failed: {e}"), ToastOptions::new()),
                                            }
                                        }
                                        busy.set(false);
                                    });
                                }
                            },
                            RotateCwIcon { class: "w-3.5 h-3.5".to_string() }
                            "Rotate Encryption Keys (PCS)"
                        }
                    }

                    if is_last_admin && !is_disbanded {
                        div { class: "rounded-xl bg-amber-500/10 border border-amber-500/30 p-3 text-xs text-amber-700 dark:text-amber-300 flex items-start gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span { "You are the last admin. Promote another member before leaving, or disband the group." }
                        }
                    }

                    div { class: "flex flex-wrap gap-2 pt-1",
                        if !is_solo && !is_disbanded {
                            button {
                                r#type: "button",
                                disabled: *busy.read() || is_last_admin,
                                class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl border border-destructive/40 text-destructive hover:bg-destructive/10 text-xs font-semibold disabled:opacity-40 cursor-pointer",
                                onclick: move |_| show_leave_confirm.set(true),
                                LogOutIcon { class: "w-3.5 h-3.5".to_string() }
                                "Leave Group (SelfRemove)"
                            }
                        }
                        if is_admin && group.can_disband && !is_disbanded {
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl bg-destructive text-destructive-foreground hover:opacity-90 text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                onclick: move |_| show_disband_confirm.set(true),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Disband Group"
                            }
                        }
                        if is_solo || is_disbanded {
                            button {
                                r#type: "button",
                                disabled: *busy.read(),
                                class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl bg-destructive text-destructive-foreground hover:opacity-90 text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                onclick: move |_| show_delete_confirm.set(true),
                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                "Delete Local Group"
                            }
                        }
                    }
                }
            }

            // Confirmation dialogs (`ConfirmModal`, `dismissible: !busy`)
            if *show_disband_confirm.read() {
                ConfirmModal {
                    title: "Disband Encrypted Group?".to_string(),
                    message: "Disbanding is irreversible. All members will see a disbanded banner and messaging will be permanently closed. Existing local history remains readable.".to_string(),
                    confirm_text: Some("Disband Permanently".to_string()),
                    destructive: true,
                    busy: *busy.read(),
                    on_cancel: move |_| show_disband_confirm.set(false),
                    on_confirm: {
                        let gid_disband = gid.clone();
                        move |_| {
                            let gid = gid_disband.clone();
                            let toast = toast;
                            busy.set(true);
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.disband_group(gid).await {
                                        Ok(()) => {
                                            show_disband_confirm.set(false);
                                            toast.info("Group disbanded (banner kept)".to_string(), ToastOptions::new());
                                        }
                                        Err(e) => toast.error(format!("Disband failed: {e}"), ToastOptions::new()),
                                    }
                                }
                                busy.set(false);
                            });
                        }
                    },
                }
            }

            if *show_pq_upgrade_confirm.read() {
                ConfirmModal {
                    title: "Upgrade to Post-Quantum (0x0020)?".to_string(),
                    message: "This initiates an MLS ReInit (0x8010) from classical 0x0001 to MLKEM768-X25519 + ChaCha20-Poly1305 + SHA-384 + ML-DSA-44 (0x0020). If any members have not yet offered post-quantum keys, a key request will be sent first; once all peers respond, a fresh post-quantum successor group opens automatically.".to_string(),
                    confirm_text: Some("Start PQ Upgrade".to_string()),
                    destructive: false,
                    busy: *busy.read(),
                    on_cancel: move |_| show_pq_upgrade_confirm.set(false),
                    on_confirm: {
                        let gid_pq = gid.clone();
                        move |_| {
                            let gid = gid_pq.clone();
                            let toast = toast;
                            busy.set(true);
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.upgrade_group_to_post_quantum(gid).await {
                                        Ok(msg) => {
                                            show_pq_upgrade_confirm.set(false);
                                            toast.success(msg, ToastOptions::new());
                                        }
                                        Err(e) => toast.error(e, ToastOptions::new()),
                                    }
                                }
                                busy.set(false);
                            });
                        }
                    },
                }
            }

            if let Some((rm_pk, rm_name)) = pending_remove_member.read().clone() {
                ConfirmModal {
                    title: format!("Remove {rm_name}?"),
                    message: "Removing this member commits an MLS epoch rotation and revokes their access to future encrypted messages.".to_string(),
                    confirm_text: Some("Remove Member".to_string()),
                    destructive: true,
                    busy: *busy.read(),
                    on_cancel: move |_| pending_remove_member.set(None),
                    on_confirm: {
                        let gid_rm = gid.clone();
                        move |_| {
                            let gid = gid_rm.clone();
                            let pk = rm_pk.clone();
                            let toast = toast;
                            busy.set(true);
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.remove_member(gid, pk).await {
                                        Ok(_) => {
                                            pending_remove_member.set(None);
                                            toast.success("Member removed".to_string(), ToastOptions::new());
                                        }
                                        Err(e) => toast.error(format!("Remove failed: {e}"), ToastOptions::new()),
                                    }
                                }
                                busy.set(false);
                            });
                        }
                    },
                }
            }

            if *show_leave_confirm.read() {
                ConfirmModal {
                    title: "Leave Encrypted Group?".to_string(),
                    message: "Leaving publishes an MLS SelfRemove proposal. You will stop receiving future messages until re-invited.".to_string(),
                    confirm_text: Some("Leave Group".to_string()),
                    destructive: true,
                    busy: *busy.read(),
                    on_cancel: move |_| show_leave_confirm.set(false),
                    on_confirm: {
                        let gid_leave = gid.clone();
                        move |_| {
                            let gid = gid_leave.clone();
                            let toast = toast;
                            busy.set(true);
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.leave_group(gid).await {
                                        Ok(()) => {
                                            show_leave_confirm.set(false);
                                            toast.info("Left encrypted group".to_string(), ToastOptions::new());
                                            let _ = nav.replace(route_paths::marmot());
                                        }
                                        Err(e) => toast.error(format!("Leave failed: {e}"), ToastOptions::new()),
                                    }
                                }
                                busy.set(false);
                            });
                        }
                    },
                }
            }

            if *show_delete_confirm.read() {
                ConfirmModal {
                    title: "Delete Local Group?".to_string(),
                    message: "This permanently wipes local encrypted history and MLS state for this group on this device.".to_string(),
                    confirm_text: Some("Delete Locally".to_string()),
                    destructive: true,
                    busy: *busy.read(),
                    on_cancel: move |_| show_delete_confirm.set(false),
                    on_confirm: {
                        let gid_del = gid.clone();
                        move |_| {
                            let gid = gid_del.clone();
                            let toast = toast;
                            busy.set(true);
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.delete_solo_group(gid).await {
                                        Ok(()) => {
                                            show_delete_confirm.set(false);
                                            toast.info("Group deleted locally".to_string(), ToastOptions::new());
                                            let _ = nav.replace(route_paths::marmot());
                                        }
                                        Err(e) => toast.error(format!("Delete failed: {e}"), ToastOptions::new()),
                                    }
                                }
                                busy.set(false);
                            });
                        }
                    },
                }
            }

            if let Some(next_admins) = pending_demote_admins.read().clone() {
                ConfirmModal {
                    title: "Remove Last Group Admin?".to_string(),
                    message: "Leaving this group with zero admins prevents future membership changes, metadata updates, and disbandment. Are you sure you want to proceed?".to_string(),
                    confirm_text: Some("Proceed Anyway".to_string()),
                    destructive: true,
                    busy: *busy.read(),
                    on_cancel: move |_| pending_demote_admins.set(None),
                    on_confirm: {
                        let gid_role = gid.clone();
                        move |_| {
                            let gid = gid_role.clone();
                            let admins = next_admins.clone();
                            let toast = toast;
                            busy.set(true);
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.set_admin_pubkeys(gid, admins).await {
                                        Ok(_) => {
                                            pending_demote_admins.set(None);
                                            toast.success("Admin list updated".to_string(), ToastOptions::new());
                                        }
                                        Err(e) => toast.error(format!("Role change failed: {e}"), ToastOptions::new()),
                                    }
                                }
                                busy.set(false);
                            });
                        }
                    },
                }
            }

            // 0x8005 Disappearing Timer Sheet with Shortening Consequence Confirmation
            Sheet {
                open: Some(*show_timer_sheet.read()),
                on_open_change: move |next| show_timer_sheet.set(next),
                SheetContent { side: SheetSide::Bottom, class: Some("max-w-lg mx-auto rounded-t-2xl".to_string()),
                    SheetHeader {
                        SheetTitle { "Disappearing Message Timer (0x8005)" }
                    }
                    div { class: "p-4 space-y-3",
                        p { class: "text-xs text-muted-foreground",
                            "New messages sent in subsequent epochs will automatically expire after this duration. Existing messages retain their original epoch expiry."
                        }
                        div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2",
                            for &(secs, label) in RETENTION_PRESETS {
                                {
                                    let selected = pending_ttl_secs
                                        .read()
                                        .unwrap_or(current_retention)
                                        == secs;
                                    rsx! {
                                        button {
                                            key: "ttl-sheet-{secs}",
                                            r#type: "button",
                                            class: if selected {
                                                "py-2 px-3 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                            } else {
                                                "py-2 px-3 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground cursor-pointer"
                                            },
                                            onclick: move |_| pending_ttl_secs.set(Some(secs)),
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(chosen) = *pending_ttl_secs.read() {
                            {
                                let is_shortening = chosen > 0
                                    && (current_retention == 0 || chosen < current_retention);
                                let gid_ttl = gid.clone();
                                rsx! {
                                    if is_shortening {
                                        div { class: "rounded-xl bg-amber-500/12 border border-amber-500/30 p-3 text-xs text-amber-700 dark:text-amber-300 space-y-1",
                                            p { class: "font-semibold", "Confirm shorter retention window" }
                                            p { "Setting the timer to {format_retention_label(chosen)} commits an MLS 0x8005 update for all members. New messages will automatically disappear after {format_retention_label(chosen)}." }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *busy.read(),
                                        class: "w-full py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 disabled:opacity-50 cursor-pointer",
                                        onclick: move |_| {
                                            let gid = gid_ttl.clone();
                                            let toast = toast;
                                            busy.set(true);
                                            spawn(async move {
                                                if let Some(port) = marmot_ui_port() {
                                                    match port.set_disappearing_timer(gid, chosen).await {
                                                        Ok(_) => {
                                                            toast.success(
                                                                format!("Disappearing timer set to {}", format_retention_label(chosen)),
                                                                ToastOptions::new(),
                                                            );
                                                            show_timer_sheet.set(false);
                                                        }
                                                        Err(e) => toast.error(format!("Timer update failed: {e}"), ToastOptions::new()),
                                                    }
                                                }
                                                busy.set(false);
                                            });
                                        },
                                        if is_shortening { "Confirm & Apply Shorter Timer" } else { "Apply Timer" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Developer MLS Diagnostics Drawer
            Sheet {
                open: Some(*show_diag_sheet.read()),
                on_open_change: move |next| show_diag_sheet.set(next),
                SheetContent { side: SheetSide::Right, class: Some("w-full sm:max-w-md flex flex-col".to_string()),
                    SheetHeader {
                        SheetTitle { "MLS Diagnostics" }
                    }
                    div {
                        "data-chunk-sentinel": "{MARMOT_CHUNK_SENTINEL}",
                        class: "flex-1 min-h-0 overflow-y-auto p-4 space-y-3 text-xs scrollbar-minimal",
                        if *diag_loading.read() {
                            div { class: "flex items-center gap-2 py-6 justify-center text-muted-foreground",
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                span { "Loading MLS diagnostics…" }
                            }
                        } else if let Some(ref d) = *diag_snapshot.read() {
                            div { class: "rounded-xl border border-border bg-card p-3 space-y-2",
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Ciphersuite" }
                                    span { class: "font-mono font-semibold text-foreground",
                                        "0x{d.ciphersuite:04X} ({d.ciphersuite_name})"
                                    }
                                }
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Epoch" }
                                    span { class: "font-mono text-foreground", "{d.epoch}" }
                                }
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Lifecycle" }
                                    span { class: "font-mono text-foreground", "{group.lifecycle:?}" }
                                }
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Encrypted Media" }
                                    span { class: "font-mono text-foreground",
                                        if group.encrypted_media_v2 { "encrypted-media-v2" } else { "encrypted-media-v1" }
                                    }
                                }
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Members / Leaves" }
                                    span { class: "font-mono text-foreground",
                                        "{d.member_count} / {d.leaf_count}"
                                    }
                                }
                                div { class: "flex justify-between gap-2",
                                    span { class: "text-muted-foreground", "Pending Commit / Deferred" }
                                    span { class: "font-mono text-foreground",
                                        "{d.has_pending_commit} / {d.has_deferred_peels}"
                                    }
                                }
                                if let Some(ref reason) = d.quarantined_reason {
                                    div { class: "rounded-lg bg-destructive/10 border border-destructive/30 px-2.5 py-1.5 text-destructive",
                                        "Quarantined: {reason}"
                                    }
                                }
                                div { class: "space-y-0.5 pt-1 border-t border-border/50",
                                    span { class: "text-muted-foreground block", "MLS Group ID" }
                                    code { class: "block text-[10px] font-mono break-all text-foreground", "{d.mls_group_id_hex}" }
                                }
                                div { class: "space-y-0.5",
                                    span { class: "text-muted-foreground block", "Active Nostr Route (#h)" }
                                    code { class: "block text-[10px] font-mono break-all text-foreground", "{d.nostr_group_id_hex}" }
                                }
                                if !d.past_nostr_group_ids.is_empty() {
                                    div { class: "space-y-0.5",
                                        span { class: "text-muted-foreground block", "Retained Overlap Routes ({d.past_nostr_group_ids.len()})" }
                                        for h in &d.past_nostr_group_ids {
                                            code { key: "ph-{h}", class: "block text-[10px] font-mono break-all text-muted-foreground", "{h}" }
                                        }
                                    }
                                }
                            }

                            div { class: "rounded-xl border border-border bg-card p-3 space-y-2",
                                p { class: "font-semibold text-foreground",
                                    "Required Extensions ({d.required_extensions.len()}) · App Components ({d.required_app_components.len()})"
                                }
                                div { class: "flex flex-wrap gap-1",
                                    for ext in &d.required_extensions {
                                        span { key: "rext-{ext}", class: "px-2 py-0.5 rounded-md bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 font-mono text-[10px]",
                                            "ext:0x{ext:04X}"
                                        }
                                    }
                                    for comp in &d.required_app_components {
                                        span { key: "rcomp-{comp}", class: "px-2 py-0.5 rounded-md bg-blue-500/12 text-blue-600 dark:text-blue-400 font-mono text-[10px]",
                                            "comp:0x{comp:04X}"
                                        }
                                    }
                                }
                                if !d.upgradeable_extensions.is_empty()
                                    || !d.upgradeable_proposals.is_empty()
                                    || !d.upgradeable_app_components.is_empty()
                                {
                                    p { class: "font-semibold text-foreground pt-2", "Upgradeable Capabilities" }
                                    div { class: "flex flex-wrap gap-1",
                                        for ext in &d.upgradeable_extensions {
                                            span { key: "uext-{ext}", class: "px-2 py-0.5 rounded-md bg-amber-500/12 text-amber-600 dark:text-amber-400 font-mono text-[10px]",
                                                "ext:0x{ext:04X}"
                                            }
                                        }
                                        for prop in &d.upgradeable_proposals {
                                            span { key: "uprop-{prop}", class: "px-2 py-0.5 rounded-md bg-amber-500/12 text-amber-600 dark:text-amber-400 font-mono text-[10px]",
                                                "prop:0x{prop:04X}"
                                            }
                                        }
                                        for comp in &d.upgradeable_app_components {
                                            span { key: "ucomp-{comp}", class: "px-2 py-0.5 rounded-md bg-amber-500/12 text-amber-600 dark:text-amber-400 font-mono text-[10px]",
                                                "comp:0x{comp:04X}"
                                            }
                                        }
                                    }
                                    if is_admin && !is_disbanded {
                                        button {
                                            r#type: "button",
                                            disabled: *busy.read(),
                                            class: "w-full mt-2 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold cursor-pointer",
                                            onclick: {
                                                let gid_upg = gid.clone();
                                                move |_| {
                                                    let gid = gid_upg.clone();
                                                    let toast = toast;
                                                    busy.set(true);
                                                    spawn(async move {
                                                        if let Some(port) = marmot_ui_port() {
                                                            match port.upgrade_group_capabilities(gid.clone()).await {
                                                                Ok(_) => {
                                                                    toast.success("Group capabilities upgraded".to_string(), ToastOptions::new());
                                                                    diag_snapshot.set(port.get_group_diagnostics(gid).await.ok());
                                                                }
                                                                Err(e) => toast.error(format!("Upgrade failed: {e}"), ToastOptions::new()),
                                                            }
                                                        }
                                                        busy.set(false);
                                                    });
                                                }
                                            },
                                            "Upgrade Capabilities Now"
                                        }
                                    }
                                }
                            }
                        } else {
                            p { class: "text-muted-foreground text-center py-6",
                                "Diagnostics unavailable for this group."
                            }
                        }
                    }
                }
            }
        }
    }
}
