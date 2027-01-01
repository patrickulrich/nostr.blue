//! NIP-29 Relay-Hosted Group Detail Route & Reusable Split-Pane Workspace.
//!
//! Features:
//! - Unified `52px` frosted header (SVG chrome only, zero raw emojis)
//! - Public groups are readable without joining; non-blocking bottom Join/Invite bar
//!   with `?invite=<code>` prefill and real NIP-29 relay `OK` handling (`duplicate:` -> member)
//! - Cross-relay Migration & Fork Detector banner (`detect_migrations_for_group`)
//! - Real server-backed Pinned Messages (`kind:39005` / `kind:9010`) bar + `Sheet`
//! - LiveKit AV presence badge (`kind:39004`)
//! - Visible cryptographically verified live Zaps (`SystemMessageType::ZapReceived`)
//! - Subgroup parent/child quick-jump strip + Create Subgroup shortcut
//! - Chat (`9`/`10`/`1068`), Threads (`11`/`1111`/`12`), Members (`39002`), and Settings tabs

use nostrblue_protocol::CompactSortExt;
use crate::components::groups::chat::{GroupChatComposer, GroupChatView};
use crate::components::groups::members::GroupMembersList;
use crate::components::groups::posts::GroupPostsView;
use crate::components::groups::settings::GroupSettings;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BellIcon, ExternalLinkIcon, LockIcon, PinIcon, PlusIcon,
    ShareIcon, ShieldIcon, TrashIcon, UsersIcon, VideoIcon, VolumeXIcon,
};
use crate::components::{
    ActionMenuPanel, ActionMenuTrigger, ClientInitializing, ConfirmModal, ShareModal,
    Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle,
};
use crate::hooks::{use_pinned_since, use_relay_subscription_to, use_stale_guard};
use crate::stores::auth_store;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::social::group_store::{
    add_group_to_user_list, cache_admins, cache_live_presence, cache_members, cache_pinned,
    cache_roles, check_membership_status, decode_relay_url, detect_migrations_for_group,
    record_admin_signed_activity,
    encode_relay_url, fetch_group_admins, fetch_group_full_fresh, fetch_group_members,
    fetch_group_messages, fetch_group_notes, get_cached_pinned, get_live_presence_tracked,
    is_authorized_moderation_event, is_group_muted, join_group, leave_group, parse_group_admins,
    parse_group_live_presence, parse_group_members, parse_group_message, parse_group_metadata,
    parse_group_note, parse_group_pins, parse_group_roles, remove_group_from_user_list,
    toggle_group_mute, toggle_server_pin_message, track_previous_event, Group, GroupAdmin,
    GroupMembershipStatus, GroupMessage, GroupMigrationAlert, GroupNote, GroupPin,
    JoinOutcome, SystemMessageType, KIND_GROUP_LIVEKIT, KIND_GROUP_METADATA, KIND_GROUP_NOTE,
    KIND_GROUP_NOTE_REPLY, KIND_GROUP_PINNED, KIND_NIP22_COMMENT, KIND_PIN_EVENT, KIND_POLL,
    KIND_ZAP_RECEIPT,
};
use crate::utils::{is_valid_http_url, profile_prefetch};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::key::PublicKey;
use std::collections::HashSet;
use std::time::Duration;

const MESSAGES_PAGE_SIZE: usize = 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GroupTab {
    Chat,
    Threads,
    Members,
    Settings,
}

#[component]
pub fn GroupDetail(
    encoded_relay: String,
    group_id: String,
    invite: Option<String>,
) -> Element {
    let relay_url = decode_relay_url(&encoded_relay).unwrap_or_default();
    if relay_url.is_empty() {
        return rsx! {
            div { class: "min-h-dynamic-screen flex flex-col items-center justify-center p-6 text-center text-muted-foreground",
                p { class: "text-sm font-semibold text-foreground", "Invalid group relay URL" }
                Link {
                    to: crate::route_paths::groups(),
                    class: "mt-4 px-4 py-2 rounded-xl bg-blue-500 text-white text-xs font-medium",
                    "Back to Groups"
                }
            }
        };
    }

    rsx! {
        for (relay_url, group_id, invite) in std::iter::once((relay_url, group_id, invite)) {
            GroupWorkspace {
                key: "{relay_url}|{group_id}",
                relay_url,
                group_id,
                invite,
                embedded: false,
            }
        }
    }
}

/// Reusable NIP-29 group workspace hosted either full-screen (`GroupDetail`)
/// or inside the desktop `xl:` split-pane (`Groups`).
#[component]
pub fn GroupWorkspace(
    relay_url: String,
    group_id: String,
    invite: Option<String>,
    #[props(default = false)] embedded: bool,
) -> Element {
    let toast = consume_toast();
    let nav = use_navigator();
    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let auth_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();

    let mut group = use_signal(|| None::<Group>);
    let mut messages = use_signal(Vec::<GroupMessage>::new);
    let mut notes_list = use_signal(Vec::<GroupNote>::new);
    let mut members_list = use_signal(Vec::<String>::new);
    let mut admins_list = use_signal(Vec::<GroupAdmin>::new);
    let mut membership = use_signal(|| GroupMembershipStatus::NotInGroup);
    let mut ts_admins = use_signal(|| 0u64);
    let mut ts_members = use_signal(|| 0u64);
    let mut ts_roles = use_signal(|| 0u64);
    let mut ts_pins = use_signal(|| 0u64);
    let mut ts_livekit = use_signal(|| 0u64);
    let mut active_tab = use_signal(|| GroupTab::Chat);
    let mut loading = use_signal(|| true);
    let mut loading_older = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_ts = use_signal(|| None::<u64>);
    let mut notes_loading_more = use_signal(|| false);
    let mut notes_has_more = use_signal(|| false);
    let mut notes_oldest_ts = use_signal(|| None::<u64>);

    let mut joining = use_signal(|| false);
    let initial_invite = invite.unwrap_or_default();
    let initial_show_invite = !initial_invite.is_empty();
    let mut invite_code = use_signal(move || initial_invite);
    let mut show_invite_input = use_signal(move || initial_show_invite);

    let mut reply_to: Signal<Option<GroupMessage>> = use_signal(|| None);
    let mut editing: Signal<Option<GroupMessage>> = use_signal(|| None);

    let mut show_menu = use_signal(|| false);
    let mut show_leave_confirm = use_signal(|| false);
    let mut leaving = use_signal(|| false);
    let mut show_share = use_signal(|| false);
    let mut show_pins_sheet = use_signal(|| false);

    let load_guard = use_stale_guard();

    // Subscription-target relay lifecycle
    let group_relays_ready = use_signal(|| false);
    let mut added_group_relays: Signal<Vec<String>> = use_signal(Vec::new);
    {
        let relay_for_pool = relay_url.clone();
        let mut relays_ready = group_relays_ready;
        let mut added = added_group_relays;
        use_effect(use_reactive(&relay_for_pool, move |r_url: String| {
            relays_ready.set(false);
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                crate::services::admission_policy::record_relay_purpose(
                    &r_url,
                    crate::services::admission_policy::AuthRelayPurpose::Group,
                );
                let membership =
                    crate::stores::relay::room_relays::ensure_room_relays(&client, &[r_url]).await;
                crate::stores::relay::room_relays::retain_view_relays(&membership.newly_added);
                let mut tracked = added.peek().clone();
                for url in membership.newly_added {
                    if !tracked.contains(&url) {
                        tracked.push(url);
                    }
                }
                added.set(tracked);
                relays_ready.set(true);
            });
        }));
    }
    use_drop(move || {
        let added = added_group_relays
            .try_write()
            .ok()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_default();
        if !added.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "group_relays_cleanup",
                async move {
                    crate::stores::relay::room_relays::release_view_relays(&added);
                    if let Some(client) = crate::stores::nostr_client::get_client() {
                        crate::stores::relay::room_relays::cleanup_room_relays(&client, &added)
                            .await;
                    }
                },
            );
        }
    });

    // Initial full load (metadata, admins, members, roles, pins, livekit, chat history, threads)
    use_effect(use_reactive(
        (&relay_url, &group_id, &client_ready, &auth_pubkey),
        move |(r_url, gid, ready, pk_opt)| {
            let stamp = load_guard.bump();
            group.set(None);
            admins_list.set(Vec::new());
            members_list.set(Vec::new());
            membership.set(GroupMembershipStatus::NotInGroup);
            ts_admins.set(0);
            ts_members.set(0);
            ts_roles.set(0);
            ts_pins.set(0);
            ts_livekit.set(0);
            active_tab.set(GroupTab::Chat);
            messages.write().clear();
            notes_list.write().clear();
            reply_to.set(None);
            editing.set(None);
            oldest_ts.set(None);
            has_more.set(true);
            notes_oldest_ts.set(None);
            notes_has_more.set(false);
            notes_loading_more.set(false);

            if !ready {
                return;
            }
            let session_gen = auth_store::session_generation();
            loading.set(true);

            spawn(async move {
                if let Ok(g) = fetch_group_full_fresh(&r_url, &gid).await {
                    if load_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                        return;
                    }
                    group.set(Some(g));
                }

                // Populate admins & members (already cached by fetch_group_full_fresh; fallback if missing)
                let mut adms = crate::stores::social::group_store::get_cached_admins(&r_url, &gid);
                if adms.is_empty()
                    && let Ok(fetched) = fetch_group_admins(&r_url, &gid).await
                {
                    adms = fetched;
                }
                let mut mems: Vec<String> =
                    crate::stores::social::group_store::get_cached_members(&r_url, &gid)
                        .into_iter()
                        .collect();
                if mems.is_empty()
                    && let Ok(fetched) = fetch_group_members(&r_url, &gid).await
                {
                    mems = fetched.into_iter().collect();
                }

                if load_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                    return;
                }
                admins_list.set(adms);
                members_list.set(mems);

                if let Some(ref pk) = pk_opt {
                    if let Ok(status) = check_membership_status(&r_url, &gid, pk).await
                        && !load_guard.is_stale(stamp)
                        && auth_store::session_current(session_gen)
                    {
                        membership.set(status);
                    }
                } else {
                    membership.set(GroupMembershipStatus::NotInGroup);
                }

                // Fetch chat history & threads in parallel (even for non-members on public groups!)
                let (msgs_res, notes_res) = futures::join!(
                    fetch_group_messages(&r_url, &gid, MESSAGES_PAGE_SIZE, None),
                    fetch_group_notes(&r_url, &gid, 50, None),
                );
                if load_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                    return;
                }
                if let Ok(mut fetched_msgs) = msgs_res {
                    fetched_msgs.sort_compact_by_key(|m| (m.created_at, m.id.clone()));
                    let oldest_msg_ts = fetched_msgs.first().map(|m| m.created_at);
                    has_more.set(!fetched_msgs.is_empty() && oldest_msg_ts.is_some_and(|t| t > 1));
                    oldest_ts.set(oldest_msg_ts);
                    let pks: Vec<PublicKey> = fetched_msgs
                        .iter()
                        .filter_map(|m| PublicKey::from_hex(&m.author).ok())
                        .collect();
                    messages.set(fetched_msgs);
                    spawn(async move {
                        profile_prefetch::prefetch_pubkeys(pks).await;
                    });
                }
                if let Ok(fetched_notes) = notes_res {
                    let min_note_ts = fetched_notes.iter().map(|n| n.created_at).min();
                    notes_oldest_ts.set(min_note_ts);
                    notes_has_more.set(
                        !fetched_notes.is_empty() && min_note_ts.is_some_and(|t| t > 1),
                    );
                    notes_list.set(fetched_notes);
                }
                loading.set(false);
            });
        },
    ));

    // Live relay-authored metadata/state subscription (`39000`–`39005`)
    let relays_ready = *group_relays_ready.read();
    let live_events_since = nostr_sdk::prelude::Timestamp::from(
        use_pinned_since((relay_url.clone(), group_id.clone()))
            .as_secs()
            .saturating_sub(15),
    );
    let cached_relay_pk =
        crate::stores::relay::nip11_info::cached_relay_signing_pubkey(&relay_url);
    let metadata_sub_filter = relays_ready.then(|| {
        crate::stores::social::group_store::group_metadata_subscription_filter(
            &group_id,
            cached_relay_pk,
        )
    });
    let events_sub_filter = relays_ready.then(|| {
        crate::stores::social::group_store::group_subscription_filter(&group_id)
            .since(live_events_since)
    });

    {
        let sub_relay = relay_url.clone();
        let sub_gid = group_id.clone();
        use_relay_subscription_to(
            metadata_sub_filter,
            None,
            vec![relay_url.clone()],
            move |event| {
                let relay_pk =
                    crate::stores::relay::nip11_info::cached_relay_signing_pubkey(&sub_relay);
                // Pin live 39000-39005 state events to the relay's NIP-11 signing pubkey,
                // falling back to the already-loaded group metadata author when NIP-11 is
                // unavailable, and fail closed if neither is known.
                let pinned_pk = relay_pk.or_else(|| {
                    group
                        .peek()
                        .as_ref()
                        .and_then(|g| g.event.as_ref())
                        .map(|ev| ev.pubkey)
                });
                let Some(expected_pk) = pinned_pk else {
                    return;
                };
                if event.pubkey != expected_pk {
                    return;
                }
                let ev_ts = event.created_at.as_secs();
                match event.kind.as_u16() {
                    KIND_GROUP_METADATA => {
                        if let Some(mut g) = parse_group_metadata(event, &sub_relay) {
                            g.relay_verified = relay_pk.is_some();
                            let is_newer = group
                                .peek()
                                .as_ref()
                                .is_none_or(|cur| g.created_at >= cur.created_at);
                            if is_newer {
                                group.set(Some(g));
                            }
                        }
                    }
                    39001 if ev_ts >= *ts_admins.peek() => {
                        // Fail closed on live admin list updates unless verified against NIP-11 relay pubkey.
                        if relay_pk.is_none_or(|pk| event.pubkey != pk) {
                            return;
                        }
                        ts_admins.set(ev_ts);
                        let adms = parse_group_admins(event);
                        cache_admins(&sub_relay, &sub_gid, adms.clone());
                        let current_me = auth_store::AUTH_STATE.peek().pubkey.clone();
                        if let Some(me) = current_me {
                            if let Some(adm) =
                                adms.iter().find(|a| a.pubkey.eq_ignore_ascii_case(&me))
                            {
                                membership.set(GroupMembershipStatus::Admin {
                                    role: adm.role.clone(),
                                });
                            } else {
                                let was_admin = matches!(
                                    *membership.peek(),
                                    GroupMembershipStatus::Admin { .. }
                                );
                                if was_admin {
                                    let is_still_member = members_list
                                        .peek()
                                        .iter()
                                        .any(|m| m.eq_ignore_ascii_case(&me));
                                    membership.set(if is_still_member {
                                        GroupMembershipStatus::Member
                                    } else {
                                        GroupMembershipStatus::NotInGroup
                                    });
                                }
                            }
                        }
                        admins_list.set(adms);
                    }
                    39002 if ev_ts >= *ts_members.peek() => {
                        // Fail closed on live member list updates unless verified against NIP-11 relay pubkey.
                        if relay_pk.is_none_or(|pk| event.pubkey != pk) {
                            return;
                        }
                        ts_members.set(ev_ts);
                        let mems = parse_group_members(event);
                        let set: HashSet<String> = mems.iter().cloned().collect();
                        cache_members(&sub_relay, &sub_gid, set);
                        let current_me = auth_store::AUTH_STATE.peek().pubkey.clone();
                        if let Some(me) = current_me
                            && mems.iter().any(|m| m.eq_ignore_ascii_case(&me))
                        {
                            let should_promote = matches!(
                                *membership.peek(),
                                GroupMembershipStatus::NotInGroup
                                    | GroupMembershipStatus::Pending
                                    | GroupMembershipStatus::NotInGroupButKnown
                            );
                            if should_promote {
                                membership.set(GroupMembershipStatus::Member);
                            }
                        }
                        members_list.set(mems);
                    }
                    39003 if ev_ts >= *ts_roles.peek() => {
                        ts_roles.set(ev_ts);
                        cache_roles(&sub_relay, &sub_gid, parse_group_roles(event));
                    }
                    KIND_GROUP_LIVEKIT if ev_ts >= *ts_livekit.peek() => {
                        ts_livekit.set(ev_ts);
                        cache_live_presence(&sub_relay, &sub_gid, parse_group_live_presence(event));
                    }
                    KIND_GROUP_PINNED if ev_ts >= *ts_pins.peek() => {
                        ts_pins.set(ev_ts);
                        cache_pinned(&sub_relay, &sub_gid, parse_group_pins(event));
                    }
                    _ => {}
                }
            },
        );
    }

    // Live `#h`-tagged group activity subscription
    {
        let sub_relay = relay_url.clone();
        let sub_gid = group_id.clone();
        use_relay_subscription_to(
            events_sub_filter,
            None,
            vec![relay_url.clone()],
            move |event| {
                match event.kind.as_u16() {
                    9 | 10 | KIND_POLL => {
                        if let Some(msg) = parse_group_message(event) {
                            let author_lower = msg.author.to_ascii_lowercase();
                            if admins_list
                                .peek()
                                .iter()
                                .any(|a| a.pubkey.eq_ignore_ascii_case(&author_lower))
                            {
                                record_admin_signed_activity(&sub_relay, &sub_gid, &author_lower);
                            }
                            track_previous_event(&sub_relay, &sub_gid, &msg.id, &msg.author);
                            let mut current = messages.write();
                            if !current.iter().any(|m| m.id == msg.id) {
                                let pos = current
                                    .iter()
                                    .position(|m| m.created_at > msg.created_at)
                                    .unwrap_or(current.len());
                                current.insert(pos, msg);
                            }
                        }
                    }
                    7 => {
                        let target_id = event
                            .tags
                            .iter()
                            .find(|t| t.as_slice().first().map(String::as_str) == Some("e"))
                            .and_then(|t| t.as_slice().get(1).cloned());
                        if let Some(tid) = target_id {
                            let rx = if event.content.trim().is_empty() {
                                "❤️".to_string()
                            } else {
                                event.content.trim().to_string()
                            };
                            let reactor = event.pubkey.to_hex();
                            let mut current = messages.write();
                            if let Some(msg) = current.iter_mut().find(|m| m.id == tid) {
                                let entry = msg.reactions.entry(rx).or_default();
                                if !entry.contains(&reactor) {
                                    entry.push(reactor);
                                }
                            }
                        }
                    }
                    KIND_GROUP_NOTE | KIND_NIP22_COMMENT | KIND_GROUP_NOTE_REPLY => {
                        if let Some(note) = parse_group_note(event) {
                            let mut current = notes_list.write();
                            if !current.iter().any(|n| n.id == note.id) {
                                current.insert(0, note);
                            }
                        }
                    }
                    KIND_PIN_EVENT => {
                        let relay_pk = crate::stores::relay::nip11_info::cached_relay_signing_pubkey(
                            &sub_relay,
                        );
                        let admin_pks: HashSet<String> = admins_list
                            .peek()
                            .iter()
                            .map(|a| a.pubkey.to_ascii_lowercase())
                            .collect();
                        if is_authorized_moderation_event(event, relay_pk, &admin_pks) {
                            cache_pinned(&sub_relay, &sub_gid, parse_group_pins(event));
                        }
                    }
                    KIND_ZAP_RECEIPT => {
                        let zapped = event
                            .tags
                            .iter()
                            .find(|t| t.as_slice().first().map(String::as_str) == Some("e"))
                            .and_then(|t| t.as_slice().get(1).cloned())
                            .and_then(|id| nostr::event::EventId::parse(&id).ok());
                        if let Some(zapped) = zapped {
                            let receipt = event.clone();
                            let group_for_zap = sub_gid.clone();
                            let zapped_hex = zapped.to_hex();
                            let cached_target_event = messages
                                .peek()
                                .iter()
                                .find(|m| m.id == zapped_hex)
                                .map(|m| m.event.clone());
                            let mut messages_sig = messages;
                            crate::platform::spawn::spawn_catch_unwind(
                                "group_zap_receipt",
                                async move {
                                    let target_event = match cached_target_event {
                                        Some(ev) => Some(ev),
                                        None => match crate::stores::nostr_client::get_client() {
                                            Some(c) => {
                                                c.database().event_by_id(&zapped).await.ok().flatten()
                                            }
                                            None => None,
                                        },
                                    };
                                    let Some(target_event) = target_event else {
                                        return;
                                    };
                                    let Some(port) = crate::lifecycle::engagement_port() else {
                                        return;
                                    };
                                    let allowed = port.allowed_zap_recipients(&target_event);
                                    port.prime_zap_recipient_pubkeys(allowed.clone()).await;
                                    let Some(zap) = port.verified_zap_for_recipients(
                                        &receipt,
                                        Some(&zapped),
                                        &allowed,
                                    ) else {
                                        return;
                                    };
                                    let amount = zap.amount_sats;
                                    if amount == 0 {
                                        return;
                                    }
                                    let sender_hex = zap
                                        .sender
                                        .map(|pk| pk.to_hex())
                                        .unwrap_or_else(|| receipt.pubkey.to_hex());
                                    let recipient_hex = zap
                                        .recipient
                                        .unwrap_or(target_event.pubkey)
                                        .to_hex();
                                    let zap_id = format!("zap-{}-{}", receipt.id.to_hex(), amount);
                                    let zap_msg = GroupMessage {
                                        id: zap_id.clone(),
                                        group_id: group_for_zap,
                                        author: sender_hex.clone(),
                                        content: format!("zapped {amount} sats"),
                                        created_at: receipt.created_at.as_secs(),
                                        reply_to: None,
                                        reactions: std::collections::HashMap::new(),
                                        event: receipt,
                                        is_system: true,
                                        system_type: Some(SystemMessageType::ZapReceived {
                                            sender: sender_hex,
                                            recipient: recipient_hex,
                                            amount_sats: amount,
                                            comment: String::new(),
                                        }),
                                        edited: false,
                                    };
                                    if let Ok(mut cur) = messages_sig.try_write()
                                        && !cur.iter().any(|m| m.id == zap_id)
                                    {
                                        let pos = cur
                                            .iter()
                                            .position(|m| m.created_at > zap_msg.created_at)
                                            .unwrap_or(cur.len());
                                        cur.insert(pos, zap_msg);
                                    }
                                },
                            );
                        }
                    }
                    5 => {
                        // NIP-09 self-deletion inside NIP-29 group: strictly verify
                        // the deletion author matches each deleted message's author.
                        let deleter_hex = event.pubkey.to_hex();
                        let del_ids: HashSet<String> = event
                            .tags
                            .iter()
                            .filter(|t| t.kind() == "e")
                            .filter_map(|t| t.content())
                            .map(str::to_ascii_lowercase)
                            .collect();
                        if !del_ids.is_empty() {
                            messages.write().retain(|m| {
                                !(del_ids.contains(&m.id.to_ascii_lowercase())
                                    && m.author.eq_ignore_ascii_case(&deleter_hex))
                            });
                        }
                    }
                    9000 | 9001 | 9005 => {
                        let relay_pk = crate::stores::relay::nip11_info::cached_relay_signing_pubkey(
                            &sub_relay,
                        );
                        let admin_pks: HashSet<String> = admins_list
                            .peek()
                            .iter()
                            .map(|a| a.pubkey.to_ascii_lowercase())
                            .collect();
                        if !is_authorized_moderation_event(event, relay_pk, &admin_pks) {
                            return;
                        }
                        let mod_author_lower = event.pubkey.to_hex().to_ascii_lowercase();
                        if admin_pks.contains(&mod_author_lower) {
                            record_admin_signed_activity(&sub_relay, &sub_gid, &mod_author_lower);
                        }
                        if event.kind.as_u16() == 9005 {
                            let mut deleted_any = false;
                            for tag in event.tags.iter() {
                                if tag.kind() == "e"
                                    && let Some(del_id) = tag.content()
                                {
                                    messages.write().retain(|m| m.id != del_id);
                                    deleted_any = true;
                                }
                            }
                            if deleted_any {
                                let sys = GroupMessage {
                                    id: event.id.to_hex(),
                                    group_id: sub_gid.clone(),
                                    author: event.pubkey.to_hex(),
                                    content: String::new(),
                                    created_at: event.created_at.as_secs(),
                                    reply_to: None,
                                    reactions: std::collections::HashMap::new(),
                                    event: event.clone(),
                                    is_system: true,
                                    system_type: Some(SystemMessageType::MessageDeleted {
                                        by: event.pubkey.to_hex(),
                                    }),
                                    edited: false,
                                };
                                let mut cur = messages.write();
                                if !cur.iter().any(|m| m.id == sys.id) {
                                    cur.push(sys);
                                }
                            }
                        } else if event.kind.as_u16() == 9000 {
                            if let Some(p) = event.tags.iter().find(|t| t.kind() == "p").and_then(|t| t.content()) {
                                let current_me = auth_store::AUTH_STATE.peek().pubkey.clone();
                                if current_me
                                    .as_deref()
                                    .is_some_and(|me| me.eq_ignore_ascii_case(p))
                                {
                                    membership.set(GroupMembershipStatus::Member);
                                }
                                let sys = GroupMessage {
                                    id: event.id.to_hex(),
                                    group_id: sub_gid.clone(),
                                    author: event.pubkey.to_hex(),
                                    content: String::new(),
                                    created_at: event.created_at.as_secs(),
                                    reply_to: None,
                                    reactions: std::collections::HashMap::new(),
                                    event: event.clone(),
                                    is_system: true,
                                    system_type: Some(SystemMessageType::UserJoined {
                                        pubkey: p.to_string(),
                                    }),
                                    edited: false,
                                };
                                let mut cur = messages.write();
                                if !cur.iter().any(|m| m.id == sys.id) {
                                    cur.push(sys);
                                }
                            }
                        } else if event.kind.as_u16() == 9001
                            && let Some(p) = event.tags.iter().find(|t| t.kind() == "p").and_then(|t| t.content())
                        {
                            let current_me = auth_store::AUTH_STATE.peek().pubkey.clone();
                            if current_me
                                .as_deref()
                                .is_some_and(|me| me.eq_ignore_ascii_case(p))
                            {
                                membership.set(GroupMembershipStatus::NotInGroup);
                            }
                            let sys = GroupMessage {
                                id: event.id.to_hex(),
                                group_id: sub_gid.clone(),
                                author: event.pubkey.to_hex(),
                                content: String::new(),
                                created_at: event.created_at.as_secs(),
                                reply_to: None,
                                reactions: std::collections::HashMap::new(),
                                event: event.clone(),
                                is_system: true,
                                system_type: Some(SystemMessageType::UserLeft {
                                    pubkey: p.to_string(),
                                }),
                                edited: false,
                            };
                            let mut cur = messages.write();
                            if !cur.iter().any(|m| m.id == sys.id) {
                                cur.push(sys);
                            }
                        }
                    }
                    _ => {}
                }
            },
        );
    }

    // Load older messages handler (chronological prepend)
    let relay_for_older = relay_url.clone();
    let gid_for_older = group_id.clone();
    let handle_load_older = use_callback(move |_: ()| {
        if *loading_older.peek() || !*has_more.peek() {
            return;
        }
        let Some(until_sec) = *oldest_ts.peek() else {
            has_more.set(false);
            return;
        };
        if until_sec <= 1 {
            has_more.set(false);
            return;
        }
        let r = relay_for_older.clone();
        let g = gid_for_older.clone();
        let stamp = load_guard.current();
        loading_older.set(true);
        spawn(async move {
            match fetch_group_messages(&r, &g, MESSAGES_PAGE_SIZE, Some(until_sec.saturating_sub(1)))
                .await
            {
                Ok(older) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    if older.is_empty() {
                        has_more.set(false);
                    } else {
                        let raw_oldest = older.iter().map(|m| m.created_at).min();
                        match raw_oldest {
                            Some(next_ts) if next_ts < until_sec && next_ts > 1 => {
                                oldest_ts.set(Some(next_ts));
                            }
                            Some(next_ts) => {
                                oldest_ts.set(Some(next_ts));
                                has_more.set(false);
                            }
                            None => {
                                has_more.set(false);
                            }
                        }
                        let existing: HashSet<String> =
                            messages.peek().iter().map(|m| m.id.clone()).collect();
                        let fresh: Vec<GroupMessage> = older
                            .into_iter()
                            .filter(|m| !existing.contains(&m.id))
                            .collect();
                        if !fresh.is_empty() {
                            let mut cur = messages.write();
                            let mut merged = fresh;
                            merged.append(&mut *cur);
                            merged.sort_compact_by_key(|m| (m.created_at, m.id.clone()));
                            *cur = merged;
                        }
                    }
                }
                Err(e) => log::warn!("Failed to load older group messages: {e}"),
            }
            if !load_guard.is_stale(stamp) {
                loading_older.set(false);
            }
        });
    });

    // Cursor pagination (`until`) for Group Threads (`kind:11`/`1111`/`12`)
    let relay_for_older_notes = relay_url.clone();
    let gid_for_older_notes = group_id.clone();
    let handle_load_older_notes = use_callback(move |_: ()| {
        if *notes_loading_more.peek() || !*notes_has_more.peek() {
            return;
        }
        let Some(until_sec) = *notes_oldest_ts.peek() else {
            notes_has_more.set(false);
            return;
        };
        if until_sec <= 1 {
            notes_has_more.set(false);
            return;
        }
        let r = relay_for_older_notes.clone();
        let g = gid_for_older_notes.clone();
        let stamp = load_guard.current();
        notes_loading_more.set(true);
        spawn(async move {
            match fetch_group_notes(&r, &g, 50, Some(until_sec.saturating_sub(1))).await {
                Ok(older) => {
                    if load_guard.is_stale(stamp) {
                        return;
                    }
                    if older.is_empty() {
                        notes_has_more.set(false);
                    } else {
                        let raw_oldest = older.iter().map(|n| n.created_at).min();
                        match raw_oldest {
                            Some(next_ts) if next_ts < until_sec && next_ts > 1 => {
                                notes_oldest_ts.set(Some(next_ts));
                            }
                            Some(next_ts) => {
                                notes_oldest_ts.set(Some(next_ts));
                                notes_has_more.set(false);
                            }
                            None => {
                                notes_has_more.set(false);
                            }
                        }
                        let existing: HashSet<String> =
                            notes_list.peek().iter().map(|n| n.id.clone()).collect();
                        let fresh: Vec<GroupNote> = older
                            .into_iter()
                            .filter(|n| !existing.contains(&n.id))
                            .collect();
                        if !fresh.is_empty() {
                            let mut cur = notes_list.write();
                            cur.extend(fresh);
                            cur.sort_compact_by_key(|n| std::cmp::Reverse(n.created_at));
                        }
                    }
                }
                Err(e) => log::warn!("Failed to load older group threads: {e}"),
            }
            if !load_guard.is_stale(stamp) {
                notes_loading_more.set(false);
            }
        });
    });

    // Shared join action handler
    let relay_join = relay_url.clone();
    let gid_join = group_id.clone();
    let perform_join = use_callback(move |code_opt: Option<String>| {
        if *joining.peek() {
            return;
        }
        let r = relay_join.clone();
        let g = gid_join.clone();
        let toast_c = toast;
        joining.set(true);
        spawn(async move {
            match join_group(&r, &g, None, code_opt.as_deref()).await {
                Ok(JoinOutcome::AlreadyMember) => {
                    let _ = add_group_to_user_list(&r, &g).await;
                    if !matches!(*membership.peek(), GroupMembershipStatus::Admin { .. }) {
                        membership.set(GroupMembershipStatus::Member);
                    }
                    toast_c.success(
                        "You are already a member — added to My Groups".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Ok(JoinOutcome::Accepted { .. }) => {
                    let _ = add_group_to_user_list(&r, &g).await;
                    // Re-check membership immediately (open groups admit right away)
                    if let Some(pk) = auth_store::get_pubkey()
                        && let Ok(st) = check_membership_status(&r, &g, &pk).await
                    {
                        membership.set(st);
                    }
                    toast_c.success(
                        "Join request accepted by relay".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(err) => {
                    toast_c.error(
                        format!("Join rejected: {err}"),
                        ToastOptions::new().duration(Duration::from_secs(4)),
                    );
                }
            }
            joining.set(false);
        });
    });

    if !client_ready {
        return rsx! { ClientInitializing {} };
    }

    let cur_group = group.read().clone();
    let cur_membership = membership.read().clone();
    let is_member = matches!(
        cur_membership,
        GroupMembershipStatus::Admin { .. } | GroupMembershipStatus::Member
    );
    let is_admin = matches!(cur_membership, GroupMembershipStatus::Admin { .. });
    let my_pk_for_caps = auth_pubkey.clone().unwrap_or_default();
    let chat_caps = crate::components::groups::chat::resolve_chat_capabilities(
        &admins_list.read(),
        &my_pk_for_caps,
    );
    let can_pin = chat_caps.can_pin;
    let can_moderate_delete = chat_caps.can_moderate_delete;
    let is_private = cur_group.as_ref().is_some_and(|g| g.is_private);
    let is_restricted = cur_group.as_ref().is_some_and(|g| g.is_restricted);
    let is_closed = cur_group.as_ref().is_some_and(|g| g.is_closed);
    // Public groups are ALWAYS readable; only private groups block non-members!
    let can_read = !is_private || is_member;
    let can_write = has_signer && (is_member || (!is_private && !is_restricted));

    let muted = is_group_muted(&relay_url, &group_id);
    let pinned = get_cached_pinned(&relay_url, &group_id);
    let live_presence = get_live_presence_tracked(&relay_url, &group_id);
    let live_count = live_presence
        .as_ref()
        .map(|p| p.participants.len())
        .unwrap_or(0);

    let group_name = cur_group
        .as_ref()
        .and_then(|g| g.name.clone())
        .unwrap_or_else(|| group_id.clone());
    let valid_pic = cur_group
        .as_ref()
        .and_then(|g| g.picture.as_ref())
        .filter(|u| is_valid_http_url(u))
        .cloned();

    // Migration & Fork Detector
    let migration_alert: Option<GroupMigrationAlert> = cur_group.as_ref().and_then(|g| {
        let adm_pks: Vec<String> = admins_list
            .read()
            .iter()
            .map(|a| a.pubkey.clone())
            .collect();
        detect_migrations_for_group(g, &adm_pks, &[]).into_iter().next()
    });

    let encoded_relay_now = encode_relay_url(&relay_url);
    let relay_host = relay_url
        .trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/')
        .to_string();
    let cur_tab = *active_tab.read();
    let user_pk = auth_pubkey;

    let root_height_cls = if embedded {
        "flex-1 min-h-0 flex flex-col bg-background"
    } else {
        "h-dynamic-screen pb-mobile-shell lg:pb-0 flex flex-col bg-background"
    };

    rsx! {
        div { class: "{root_height_cls}",
            // Single unified 52px frosted header (Design System §8A, SVG chrome only)
            header { class: "shrink-0 sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "px-3 sm:px-4 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                        if !embedded {
                            Link {
                                to: crate::route_paths::groups(),
                                aria_label: "Back to Groups",
                                class: "p-2 -ml-1 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                                ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        if let Some(ref pic) = valid_pic {
                            img {
                                src: "{pic}",
                                class: "w-8 h-8 rounded-xl object-cover bg-muted shrink-0",
                                alt: "{group_name}",
                            }
                        } else {
                            div { class: "w-8 h-8 rounded-xl bg-indigo-500/12 text-indigo-600 dark:text-indigo-400 flex items-center justify-center shrink-0",
                                UsersIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        div { class: "min-w-0 flex-1",
                            div { class: "flex items-center gap-1.5 min-w-0",
                                h1 { class: "text-sm sm:text-base font-bold text-foreground truncate",
                                    "{group_name}"
                                }
                                if is_private {
                                    LockIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                }
                                if cur_group.as_ref().is_some_and(|g| g.relay_verified) {
                                    ShieldIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                }
                            }
                            p { class: "text-[11px] text-muted-foreground truncate",
                                "{relay_host}"
                                if !members_list.read().is_empty() {
                                    " · {members_list.read().len()} members"
                                }
                            }
                        }
                    }

                    // Right action chrome (all SVG icons — zero raw emojis)
                    div { class: "flex items-center gap-1 shrink-0",
                        // Presence-only LiveKit AV badge (kind:39004)
                        if live_count > 0 || cur_group.as_ref().is_some_and(|g| g.has_livekit) {
                            span {
                                class: "inline-flex items-center gap-1 px-2 py-1 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[11px] font-medium",
                                title: "Live audio/video room active on this group relay",
                                VideoIcon { class: "w-3.5 h-3.5".to_string() }
                                if live_count > 0 {
                                    span { "{live_count} live" }
                                } else {
                                    span { class: "hidden sm:inline", "AV" }
                                }
                            }
                        }

                        // Server-backed Pins trigger (kind:39005)
                        if !pinned.is_empty() {
                            button {
                                r#type: "button",
                                title: "Pinned messages",
                                aria_label: "View pinned messages",
                                class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-lg text-xs font-medium text-amber-600 dark:text-amber-400 hover:bg-amber-500/10 transition cursor-pointer",
                                onclick: move |_| show_pins_sheet.set(true),
                                PinIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "{pinned.len()}" }
                            }
                        }

                        if embedded {
                            Link {
                                to: crate::route_paths::group_detail(&(encoded_relay_now.clone()), &(group_id.clone()), None),
                                title: "Open full view",
                                aria_label: "Open group full screen",
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                ExternalLinkIcon { class: "w-4 h-4".to_string() }
                            }
                        }

                        if is_member {
                            button {
                                r#type: "button",
                                title: if muted { "Unmute group" } else { "Mute group" },
                                aria_label: if muted { "Unmute group" } else { "Mute group" },
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: {
                                    let r = relay_url.clone();
                                    let g = group_id.clone();
                                    move |_| toggle_group_mute(&r, &g)
                                },
                                if muted {
                                    VolumeXIcon { class: "w-4 h-4".to_string() }
                                } else {
                                    BellIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }

                        if cur_group.as_ref().and_then(|g| g.event.as_ref()).is_some() {
                            button {
                                r#type: "button",
                                title: "Share group",
                                aria_label: "Share group",
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_share.set(true),
                                ShareIcon { class: "w-4 h-4".to_string() }
                            }
                        }

                        if is_member {
                            div { class: "relative",
                                ActionMenuTrigger {
                                    label: "Group options".to_string(),
                                    is_open: show_menu,
                                    class: Some("p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer".to_string()),
                                    icon_class: "w-4 h-4".to_string(),
                                }
                                if *show_menu.read() {
                                    ActionMenuPanel {
                                        label: "Group options".to_string(),
                                        is_open: show_menu,
                                        class: Some("absolute right-0 top-full mt-1 bg-card border border-border rounded-xl shadow-xl py-1 min-w-[165px] z-50".to_string()),
                                        if is_admin {
                                            Link {
                                                to: crate::route_paths::group_new((Some(relay_url.clone())).as_deref(), (Some(group_id.clone())).as_deref()),
                                                class: "w-full px-3 py-2 text-left hover:bg-accent text-xs font-medium flex items-center gap-2 text-foreground",
                                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                                span { "Create Subgroup" }
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "w-full px-3 py-2 text-left hover:bg-destructive/10 text-xs font-medium flex items-center gap-2 text-destructive cursor-pointer",
                                            onclick: move |_| {
                                                show_menu.set(false);
                                                show_leave_confirm.set(true);
                                            },
                                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                            span { "Leave Group" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Tabs row (visible whenever group is readable)
                if can_read {
                    div { class: "px-3 sm:px-4 flex items-center gap-1 border-t border-border/50 overflow-x-auto scrollbar-none",
                        for (tab_opt, label) in [
                            (GroupTab::Chat, "Chat"),
                            (GroupTab::Threads, "Threads"),
                            (GroupTab::Members, "Members"),
                        ] {
                            button {
                                key: "tab-{label}",
                                r#type: "button",
                                class: if cur_tab == tab_opt {
                                    "px-3 py-2 text-xs font-semibold text-blue-600 dark:text-blue-400 border-b-2 border-blue-500 whitespace-nowrap transition cursor-pointer"
                                } else {
                                    "px-3 py-2 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap transition cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(tab_opt),
                                "{label}"
                            }
                        }
                        if is_admin {
                            button {
                                r#type: "button",
                                class: if cur_tab == GroupTab::Settings {
                                    "px-3 py-2 text-xs font-semibold text-blue-600 dark:text-blue-400 border-b-2 border-blue-500 whitespace-nowrap transition cursor-pointer"
                                } else {
                                    "px-3 py-2 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap transition cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(GroupTab::Settings),
                                "Settings"
                            }
                        }
                    }
                }
            }

            // Subgroup parent / child quick-jump strip
            if let Some(ref g) = cur_group
                && (g.parent_id.is_some() || !g.child_ids.is_empty())
            {
                div { class: "shrink-0 px-3 sm:px-4 py-1.5 bg-muted/35 border-b border-border/50 flex items-center gap-1.5 overflow-x-auto scrollbar-none text-xs",
                    if let Some(ref pid) = g.parent_id {
                        Link {
                            to: crate::route_paths::group_detail(&(encoded_relay_now.clone()), &(pid.clone()), None),
                            class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full bg-background border border-border text-muted-foreground hover:text-foreground whitespace-nowrap",
                            ArrowLeftIcon { class: "w-3 h-3".to_string() }
                            span { "Parent: {pid}" }
                        }
                    }
                    for child_id in g.child_ids.iter() {
                        Link {
                            key: "child-{child_id}",
                            to: crate::route_paths::group_detail(&(encoded_relay_now.clone()), &(child_id.clone()), None),
                            class: "px-2.5 py-0.5 rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 font-medium whitespace-nowrap",
                            "#{child_id}"
                        }
                    }
                }
            }

            // Cross-relay Migration & Fork Detector Banner
            if let Some(ref alert) = migration_alert {
                {
                    let target_host = alert
                        .target_relay
                        .trim_start_matches("wss://")
                        .trim_start_matches("ws://")
                        .trim_end_matches('/')
                        .to_string();
                    rsx! {
                        div { class: "shrink-0 px-3 sm:px-4 py-2 bg-amber-500/10 border-b border-amber-500/25 flex items-center justify-between gap-3 text-xs",
                            div { class: "flex items-center gap-2 min-w-0 text-amber-800 dark:text-amber-200",
                                AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                span { class: "truncate",
                                    "Shared admins detected on "
                                    strong { "{target_host}" }
                                    if let Some(ref tn) = alert.target_name {
                                        " ({tn})"
                                    }
                                    if alert.target_newer {
                                        " — this group may have moved."
                                    } else {
                                        " — possible sibling group."
                                    }
                                }
                            }
                            Link {
                                to: crate::route_paths::group_detail(&(encode_relay_url(&alert.target_relay)), &(alert.target_group_id.clone()), None),
                                class: "px-2.5 py-1 rounded-lg bg-amber-500 text-white font-medium hover:bg-amber-600 transition shrink-0",
                                "Open"
                            }
                        }
                    }
                }
            }

            // Body
            if !can_read && !*loading.read() {
                // Private group lock gate
                div { class: "flex-1 flex flex-col items-center justify-center p-8 text-center max-w-md mx-auto space-y-4",
                    div { class: "w-14 h-14 rounded-2xl bg-amber-500/12 text-amber-500 flex items-center justify-center",
                        LockIcon { class: "w-7 h-7".to_string() }
                    }
                    div { class: "space-y-1",
                        h2 { class: "text-base font-bold text-foreground", "Private Group" }
                        if let Some(ref about) = cur_group.as_ref().and_then(|g| g.about.clone()) {
                            p { class: "text-xs text-muted-foreground leading-relaxed", "{about}" }
                        } else {
                            p { class: "text-xs text-muted-foreground", "Membership is required by this relay to read messages." }
                        }
                    }
                    if has_signer {
                        if matches!(cur_membership, GroupMembershipStatus::Pending) {
                            span { class: "px-4 py-2 rounded-xl bg-amber-500/15 text-amber-600 dark:text-amber-400 text-xs font-medium",
                                "Join request pending admin approval"
                            }
                        } else {
                            div { class: "w-full space-y-2.5",
                                if is_closed || *show_invite_input.read() {
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 text-xs font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                        placeholder: "Invite code (optional or required by relay)",
                                        value: "{invite_code}",
                                        oninput: move |e| invite_code.set(e.value()),
                                    }
                                }
                                button {
                                    r#type: "button",
                                    disabled: *joining.read(),
                                    class: "w-full py-2.5 px-4 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-sm font-medium transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        let code = invite_code.peek().trim().to_string();
                                        perform_join.call((!code.is_empty()).then_some(code));
                                    },
                                    if *joining.read() { "Requesting Access…" } else { "Request to Join Group" }
                                }
                            }
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground", "Sign in to request access to this private group." }
                    }
                }
            } else {
                // Readable workspace tabs
                match cur_tab {
                    GroupTab::Chat => rsx! {
                        div { class: "flex-1 min-h-0 flex flex-col",
                            GroupChatView {
                                messages: messages.read().clone(),
                                admins: admins_list.read().clone(),
                                can_pin,
                                can_moderate_delete,
                                relay_url: relay_url.clone(),
                                group_id: group_id.clone(),
                                loading: *loading.read(),
                                has_more: *has_more.read(),
                                pagination_loading: *loading_older.read(),
                                on_load_older: handle_load_older,
                                on_reply: move |msg: GroupMessage| reply_to.set(Some(msg)),
                                on_edit: move |msg: GroupMessage| editing.set(Some(msg)),
                                on_delete: move |eid: String| {
                                    messages.write().retain(|m| m.id != eid);
                                },
                            }

                            if can_write {
                                GroupChatComposer {
                                    relay_url: relay_url.clone(),
                                    group_id: group_id.clone(),
                                    reply_to: reply_to.read().clone(),
                                    editing: editing.read().clone(),
                                    on_clear_reply: move |_| reply_to.set(None),
                                    on_clear_edit: move |_| editing.set(None),
                                    on_deleted: move |eid: String| {
                                        messages.write().retain(|m| m.id != eid);
                                    },
                                    on_sent: move |msg: GroupMessage| {
                                        let mut cur = messages.write();
                                        if !cur.iter().any(|m| m.id == msg.id) {
                                            cur.push(msg);
                                        }
                                    },
                                }
                            } else if has_signer && !is_member {
                                // Non-blocking Join / Invite footer bar for public groups
                                div { class: "shrink-0 border-t border-border/70 bg-muted/40 backdrop-blur-md px-3 sm:px-4 py-2.5 flex flex-wrap items-center justify-between gap-2",
                                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                                        if matches!(cur_membership, GroupMembershipStatus::Pending) {
                                            span { class: "text-xs font-medium text-amber-600 dark:text-amber-400",
                                                "Your join request is pending review."
                                            }
                                        } else {
                                            span { class: "text-xs text-muted-foreground truncate",
                                                "Join this group to participate & sync it in My Groups."
                                            }
                                        }
                                    }
                                    if !matches!(cur_membership, GroupMembershipStatus::Pending) {
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            if is_closed || *show_invite_input.read() {
                                                input {
                                                    r#type: "text",
                                                    class: "w-36 px-2.5 py-1.5 text-xs font-mono rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                                    placeholder: "Invite code",
                                                    value: "{invite_code}",
                                                    oninput: move |e| invite_code.set(e.value()),
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    class: "text-xs text-muted-foreground hover:text-foreground px-2 py-1.5 cursor-pointer",
                                                    onclick: move |_| show_invite_input.set(true),
                                                    "Invite code?"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: *joining.read(),
                                                class: "px-3.5 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                                                onclick: move |_| {
                                                    let code = invite_code.peek().trim().to_string();
                                                    perform_join.call((!code.is_empty()).then_some(code));
                                                },
                                                if *joining.read() { "Joining…" } else { "Join Group" }
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "shrink-0 border-t border-border/70 px-4 py-3 text-center text-xs text-muted-foreground",
                                    "Sign in to join and post in this group"
                                }
                            }
                        }
                    },
                    GroupTab::Threads => rsx! {
                        GroupPostsView {
                            notes: notes_list.read().clone(),
                            relay_url: relay_url.clone(),
                            group_id: group_id.clone(),
                            can_write,
                            has_more: *notes_has_more.read(),
                            loading_more: *notes_loading_more.read(),
                            on_load_more: handle_load_older_notes,
                            on_note_published: move |note: GroupNote| {
                                let mut cur = notes_list.write();
                                if !cur.iter().any(|n| n.id == note.id) {
                                    cur.insert(0, note);
                                }
                            },
                        }
                    },
                    GroupTab::Members => rsx! {
                        GroupMembersList {
                            members: members_list.read().clone(),
                            admins: admins_list.read().clone(),
                            current_user: user_pk.clone(),
                            is_admin,
                            relay_url: relay_url.clone(),
                            group_id: group_id.clone(),
                        }
                    },
                    GroupTab::Settings => rsx! {
                        if let Some(ref g) = cur_group
                            && let Some(ref pk) = user_pk
                        {
                            GroupSettings {
                                group: g.clone(),
                                current_user: pk.clone(),
                            }
                        }
                    },
                }
            }

            // Server-Backed Pinned Messages Sheet (kind:39005)
            if *show_pins_sheet.read() {
                Sheet {
                    open: *show_pins_sheet.read(),
                    on_open_change: move |open: bool| show_pins_sheet.set(open),
                    SheetContent {
                        side: SheetSide::Right,
                        class: Some("w-full max-w-md overflow-y-auto scrollbar-minimal".to_string()),
                        SheetHeader {
                            SheetTitle { "Pinned Messages ({pinned.len()})" }
                        }
                        div { class: "p-4 space-y-2.5",
                            if pinned.is_empty() {
                                p { class: "text-xs text-muted-foreground", "No pinned messages in this group." }
                            } else {
                                for pin in pinned.iter() {
                                    {
                                        let msgs_snap = messages.read();
                                        let (label, body_preview, event_id_opt) = match pin {
                                            GroupPin::Event { id, .. } => {
                                                let found = msgs_snap.iter().find(|m| m.id.eq_ignore_ascii_case(id));
                                                let preview = found
                                                    .map(|m| m.content.chars().take(180).collect::<String>())
                                                    .unwrap_or_else(|| {
                                                        let short_id: String =
                                                            id.chars().take(12).collect();
                                                        format!("Event {short_id}…")
                                                    });
                                                ("Pinned Message".to_string(), preview, Some(id.clone()))
                                            }
                                            GroupPin::Address { coordinate, .. } => {
                                                ("Pinned Reference".to_string(), coordinate.clone(), None)
                                            }
                                        };
                                        let r_unpin = relay_url.clone();
                                        let g_unpin = group_id.clone();
                                        rsx! {
                                            div {
                                                key: "pin-item-{body_preview}",
                                                class: "p-3 rounded-xl bg-muted/45 border border-border/60 space-y-1.5",
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "inline-flex items-center gap-1 text-[11px] font-semibold text-amber-600 dark:text-amber-400",
                                                        PinIcon { class: "w-3 h-3".to_string() }
                                                        "{label}"
                                                    }
                                                    if can_pin
                                                        && let Some(ref eid) = event_id_opt
                                                    {
                                                        {
                                                            let eid_c = eid.clone();
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: "text-[11px] text-muted-foreground hover:text-destructive transition cursor-pointer",
                                                                    onclick: move |_| {
                                                                        let r = r_unpin.clone();
                                                                        let g = g_unpin.clone();
                                                                        let e = eid_c.clone();
                                                                        let toast_c = toast;
                                                                        spawn(async move {
                                                                            match toggle_server_pin_message(&r, &g, &e).await {
                                                                                Ok(_) => toast_c.success(
                                                                                    "Message unpinned".to_string(),
                                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                                ),
                                                                                Err(err) => toast_c.error(
                                                                                    err,
                                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                                ),
                                                                            }
                                                                        });
                                                                    },
                                                                    "Unpin"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                p { class: "text-xs text-foreground leading-relaxed break-words",
                                                    "{body_preview}"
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

            // Leave Group ConfirmModal
            if *show_leave_confirm.read() {
                ConfirmModal {
                    title: "Leave Group".to_string(),
                    message: format!("Leave “{group_name}” and remove it from your NIP-51 groups list?"),
                    confirm_text: Some(if *leaving.read() {
                        "Leaving…".to_string()
                    } else {
                        "Leave Group".to_string()
                    }),
                    cancel_text: None,
                    on_confirm: {
                        let r = relay_url.clone();
                        let g = group_id.clone();
                        move |_| {
                            if *leaving.peek() {
                                return;
                            }
                            let r = r.clone();
                            let g = g.clone();
                            let toast_c = toast;
                            leaving.set(true);
                            spawn(async move {
                                let leave_res = leave_group(&r, &g, None).await;
                                let list_res = remove_group_from_user_list(&r, &g).await;
                                leaving.set(false);
                                show_leave_confirm.set(false);
                                membership.set(GroupMembershipStatus::NotInGroup);
                                if let Err(err) = leave_res.and(list_res) {
                                    toast_c.error(
                                        err,
                                        ToastOptions::new().duration(Duration::from_secs(3)),
                                    );
                                } else {
                                    toast_c.success(
                                        "Left group".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                    if !embedded {
                                        nav.push(crate::route_paths::groups());
                                    }
                                }
                            });
                        }
                    },
                    on_cancel: move |_| show_leave_confirm.set(false),
                }
            }

            // Share Modal
            if *show_share.read()
                && let Some(ref g) = cur_group
            {
                ShareModal {
                    target: crate::components::ShareTarget::new(
                        g.name.clone().unwrap_or_else(|| g.id.clone()),
                        crate::stores::social::group_store::share_uri(g).unwrap_or_default(),
                        crate::components::ShareKind::Group,
                        g.picture.clone(),
                    ),
                    on_close: move |_| show_share.set(false),
                }
            }
        }
    }
}
