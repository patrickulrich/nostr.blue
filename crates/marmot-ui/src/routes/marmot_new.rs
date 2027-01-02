//! Composer screen for starting a new Marmot encrypted 1:1 chat or group
//! (`/marmot/new`, listed in `Route::is_composer()`).
//!
//! Built on `ComposerShell` for unified frosted chrome, signer gating, and
//! responsive width. Supports live KeyPackage readiness checks (`0x0020` PQ vs
//! `0x0001` Classical) per invited peer.

use dioxus::prelude::*;
use nostr::prelude::PublicKey;
use nostrblue_core::hooks::{TypeaheadOptions, use_profile_typeahead, use_stale_guard};
use nostrblue_core::lifecycle::{
    MARMOT_GROUPS, MarmotPeerKpStatus, PeerKpAvailability, marmot_ui_port,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::{auth_store, nostr_client, profiles, relay};
use nostrblue_icons::{CheckCircleIcon, ClockIcon, LockIcon, PlusIcon, ShieldIcon, SpinnerIcon, XIcon};
use nostrblue_protocol::format::truncate_pubkey;
use nostrblue_protocol::marmot_types::GroupLifecycle;
use nostrblue_shared_ui::components::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    SegmentedOption, UserAvatar,
};
use nostrblue_ui::toast::{ToastOptions, consume_toast};

const DISAPPEARING_PRESETS: &[(u64, &str)] = &[
    (0, "Off"),
    (3_600, "1h"),
    (86_400, "24h"),
    (7 * 86_400, "7d"),
    (30 * 86_400, "30d"),
    (90 * 86_400, "90d"),
];

#[derive(Clone, Debug, PartialEq)]
struct InvitedPeer {
    pubkey_hex: String,
    kp_status: Option<Result<MarmotPeerKpStatus, String>>,
}

#[component]
pub fn MarmotNew() -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let is_auth = auth.is_authenticated;
    let our_pk = auth.pubkey.clone().unwrap_or_default().to_ascii_lowercase();
    drop(auth);

    let marmot_opted_in = *nostrblue_core::lifecycle::MARMOT_OPTED_IN.read();
    let vault_ready = {
        use nostrblue_core::lifecycle::MarmotReadinessStateStoreExt;
        *nostrblue_core::lifecycle::MARMOT_READINESS_STATE
            .resolve()
            .vault_initialized()
            .read()
    };
    let mut enabling_marmot = use_signal(|| false);

    // Ensure Marmot engine is initialized on direct entry to `/marmot/new`
    // ONLY when the user has opted into Marmot (`P0-9`).
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let init_guard = use_stale_guard();
    use_effect(use_reactive(
        (&is_auth, &has_signer, &relays_applied, &marmot_opted_in, &vault_ready),
        move |(authed, signer_ready, relays_ready, opted_in, ready)| {
            if !authed || !signer_ready || !relays_ready || !opted_in || !ready {
                return;
            }
            let stamp = init_guard.bump();
            spawn(async move {
                if let Some(port) = marmot_ui_port() {
                    let _ = port.ensure_initialized().await;
                }
                let _ = init_guard.is_stale(stamp);
            });
        },
    ));

    let mut mode = use_signal(|| "direct".to_string()); // "direct" (1:1) | "group"
    let mut group_name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut peer_input = use_signal(String::new);
    let mut peer_input_focused = use_signal(|| false);
    let mut peers: Signal<Vec<InvitedPeer>> = use_signal(Vec::new);
    let mut custom_relays = use_signal(String::new);
    let mut disappearing_secs = use_signal(|| {
        marmot_ui_port()
            .map(|p| p.default_disappearing_secs())
            .unwrap_or(0)
    });
    let mut submitting = use_signal(|| false);
    let peer_lookup_guard = use_stale_guard();
    let empty_participants: Signal<Vec<PublicKey>> = use_signal(Vec::new);
    let typeahead = use_profile_typeahead(
        peer_input,
        peer_input_focused,
        empty_participants,
        TypeaheadOptions {
            limit: 6,
            ..Default::default()
        },
    );

    let is_group_mode = *mode.read() == "group";
    let all_peers_ready = peers.read().iter().all(|p| {
        matches!(
            p.kp_status,
            Some(Ok(ref st)) if st.valid_count > 0 && st.availability == PeerKpAvailability::Ready
        )
    });
    let can_submit = !*submitting.read()
        && all_peers_ready
        && if is_group_mode {
            !group_name.read().trim().is_empty()
        } else {
            !peers.read().is_empty()
        };

    let add_peer_hex = {
        let our_pk = our_pk.clone();
        move |hex_raw: String| {
            let mut peer_input = peer_input;
            let mut peers = peers;
            let hex = hex_raw.trim().to_ascii_lowercase();
            if *mode.peek() == "direct" && !our_pk.is_empty() && hex == our_pk {
                toast.error(
                    "Cannot start a 1:1 encrypted chat with yourself".to_string(),
                    ToastOptions::new(),
                );
                return;
            }
            if peers.peek().iter().any(|p| p.pubkey_hex == hex) {
                peer_input.set(String::new());
                return;
            }
            let mut next = peers.peek().clone();
            if *mode.peek() == "direct" {
                next.clear();
            }
            next.push(InvitedPeer {
                pubkey_hex: hex.clone(),
                kp_status: None,
            });
            peers.set(next);
            peer_input.set(String::new());

            // In 1:1 direct mode replacing the recipient invalidates any prior
            // lookup; in group mode capture `.current()` so multiple concurrent
            // peer lookups finish cleanly unless mode changes.
            let stamp = if *mode.peek() == "direct" {
                peer_lookup_guard.bump()
            } else {
                peer_lookup_guard.current()
            };
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    return;
                };
                let res = port.fetch_peer_kp_status(hex.clone()).await;
                if peer_lookup_guard.is_stale(stamp) {
                    return;
                }
                let mut list = peers.peek().clone();
                if let Some(entry) = list.iter_mut().find(|p| p.pubkey_hex == hex) {
                    entry.kp_status = Some(res);
                    peers.set(list);
                }
            });
        }
    };

    let add_peer = {
        let add_peer_hex = add_peer_hex.clone();
        move || {
            let raw = peer_input.peek().trim().to_string();
            if raw.is_empty() {
                return;
            }
            let Ok(pk) = PublicKey::parse(&raw) else {
                toast.error(
                    "Enter a valid npub1… or 64-char hex public key, or pick a profile from search"
                        .to_string(),
                    ToastOptions::new(),
                );
                return;
            };
            add_peer_hex(pk.to_hex());
        }
    };

    let our_pk_for_submit = our_pk.clone();
    let on_submit = use_callback(move |()| {
        if *submitting.peek() {
            return;
        }
        let is_group = *mode.peek() == "group";
        let name = if is_group {
            group_name.peek().trim().to_string()
        } else {
            // Unnamed 2-member groups present automatically as 1:1 chats.
            String::new()
        };
        let desc = if is_group {
            description.peek().trim().to_string()
        } else {
            String::new()
        };
        let member_pks: Vec<String> = peers.peek().iter().map(|p| p.pubkey_hex.clone()).collect();
        if !is_group && member_pks.len() == 1 {
            let target_pk = member_pks[0].to_ascii_lowercase();
            let existing = MARMOT_GROUPS.peek().iter().find(|g| {
                !g.is_device_group
                    && !g.is_removed
                    && !g.pending_confirmation
                    && g.lifecycle == GroupLifecycle::Active
                    && g.name.trim().is_empty()
                    && g.members.len() == 2
                    && g.members.iter().any(|m| m.eq_ignore_ascii_case(&target_pk))
                    && (our_pk_for_submit.is_empty()
                        || g.members
                            .iter()
                            .any(|m| m.eq_ignore_ascii_case(&our_pk_for_submit)))
            }).cloned();
            if let Some(group) = existing {
                toast.info(
                    "Opened existing encrypted chat".to_string(),
                    ToastOptions::new(),
                );
                let _ = nav.replace(route_paths::marmot_group(&group.mls_group_id_hex));
                return;
            }
        }
        let relays: Vec<String> = if is_group {
            custom_relays
                .peek()
                .split([',', '\n', ' '])
                .map(str::trim)
                .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"))
                .map(str::to_string)
                .collect()
        } else {
            Vec::new()
        };
        let ttl = *disappearing_secs.peek();
        let toast = toast;
        submitting.set(true);
        spawn(async move {
            let Some(port) = marmot_ui_port() else {
                toast.error("Marmot service unavailable".to_string(), ToastOptions::new());
                submitting.set(false);
                return;
            };
            let ttl_opt = (ttl > 0).then_some(ttl);
            match port
                .create_group(name, desc, member_pks, relays, ttl_opt)
                .await
            {
                Ok(summary) => {
                    toast.success("Encrypted chat created".to_string(), ToastOptions::new());
                    let _ = nav.replace(route_paths::marmot_group(&summary.mls_group_id_hex));
                }
                Err(e) => {
                    toast.error(format!("Creation failed: {e}"), ToastOptions::new());
                    submitting.set(false);
                }
            }
        });
    });

    if is_auth && !marmot_opted_in {
        return rsx! {
            div { class: "min-h-screen bg-background text-foreground flex items-center justify-center p-6",
                div { class: "max-w-md w-full rounded-2xl border border-border bg-card p-6 space-y-4 text-center",
                    div { class: "w-12 h-12 mx-auto rounded-2xl bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                        LockIcon { class: "w-6 h-6".to_string() }
                    }
                    h2 { class: "text-base font-bold text-foreground",
                        "Enable Marmot to Start an MLS Chat"
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Marmot encrypted chats are opt-in so your signer is never prompted without asking. Enable Marmot once to sign your device proofs (kind 450/490) and publish KeyPackages (kind 30443)."
                    }
                    div { class: "flex items-center justify-center gap-2",
                        button {
                            r#type: "button",
                            disabled: *enabling_marmot.read(),
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                if *enabling_marmot.peek() {
                                    return;
                                }
                                enabling_marmot.set(true);
                                let toast = toast;
                                spawn(async move {
                                    if let Some(port) = marmot_ui_port() {
                                        match port.enable_marmot_and_setup().await {
                                            Ok(()) => toast.success(
                                                "Marmot encrypted chats enabled".to_string(),
                                                ToastOptions::new(),
                                            ),
                                            Err(e) => toast.error(
                                                format!("Marmot setup failed: {e}"),
                                                ToastOptions::new(),
                                            ),
                                        }
                                    }
                                    enabling_marmot.set(false);
                                });
                            },
                            if *enabling_marmot.read() { "Enabling…" } else { "Enable Marmot" }
                        }
                        Link {
                            to: route_paths::dms(),
                            class: "px-3.5 py-2 rounded-xl border border-border hover:bg-accent text-xs font-medium text-foreground",
                            "Cancel"
                        }
                    }
                }
            }
        };
    }

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { LockIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { LockIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-emerald-500"),
            title: "New Encrypted Chat".to_string(),
            subtitle: Some("Marmot MLS · Forward-secret & Post-Quantum".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(route_paths::marmot().into()),
            submit_label: if is_group_mode { "Create Group".to_string() } else { "Start Chat".to_string() },
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *submitting.read(),
            on_submit: Some(on_submit),

            div { class: "space-y-4",
                ComposerSegmentedControl {
                    options: vec![
                        SegmentedOption::new("direct", "1:1 Encrypted Chat"),
                        SegmentedOption::new("group", "Encrypted Group"),
                    ],
                    value: mode.read().clone(),
                    on_change: move |next: String| {
                        peer_lookup_guard.bump();
                        mode.set(next.clone());
                        if next == "direct" {
                            description.set(String::new());
                            custom_relays.set(String::new());
                            if peers.peek().len() > 1 {
                                let first = peers.peek().first().cloned().into_iter().collect();
                                peers.set(first);
                            }
                        }
                    },
                }

                // Recipients card with live profile typeahead + KeyPackage status
                ComposerCard {
                    ComposerField {
                        label: if is_group_mode { "Invite Members (name, NIP-05, npub, or hex)".to_string() } else { "Recipient (name, NIP-05, npub, or hex)".to_string() },
                        helper: Some("Checks the recipient's published kind-30443 KeyPackages for PQ 0x0020 or classical 0x0001 support.".to_string()),
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "text",
                                value: "{peer_input}",
                                placeholder: "Search name, user@domain, npub1… or hex",
                                class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                onfocus: move |_| peer_input_focused.set(true),
                                oninput: move |e| {
                                    peer_input_focused.set(true);
                                    peer_input.set(e.value());
                                },
                                onkeydown: {
                                    let add_peer_enter = add_peer.clone();
                                    move |e: KeyboardEvent| {
                                        if e.key() == Key::Enter {
                                            e.prevent_default();
                                            add_peer_enter();
                                        }
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl bg-accent hover:bg-accent/80 text-xs font-semibold text-foreground cursor-pointer shrink-0",
                                onclick: move |_| add_peer(),
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                "Add"
                            }
                        }

                        if *peer_input_focused.read() && !peer_input.read().trim().is_empty() {
                            {
                                let suggestions = typeahead.results();
                                let searching = typeahead.is_searching();
                                rsx! {
                                    if !suggestions.is_empty() || searching {
                                        div { class: "mt-1.5 rounded-xl border border-border bg-card shadow-sm divide-y divide-border/50 max-h-56 overflow-y-auto scrollbar-minimal",
                                            for hit in suggestions {
                                                {
                                                    let hit_hex = hit.pubkey.to_hex();
                                                    let hit_name = hit.get_display_name();
                                                    let hit_nip05 = hit.nip05.clone();
                                                    let hit_pic = hit.picture.clone();
                                                    let add_hit = add_peer_hex.clone();
                                                    rsx! {
                                                        button {
                                                            key: "ta-{hit_hex}",
                                                            r#type: "button",
                                                            class: "w-full text-left px-3 py-2 flex items-center gap-2.5 hover:bg-accent/60 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                peer_input_focused.set(false);
                                                                add_hit(hit_hex.clone());
                                                            },
                                                            UserAvatar {
                                                                picture: hit_pic,
                                                                name: hit_name.clone(),
                                                                class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                                author_pubkey: Some(hit.pubkey.to_hex()),
                                                            }
                                                            div { class: "min-w-0 flex-1",
                                                                p { class: "text-xs font-semibold text-foreground truncate", "{hit_name}" }
                                                                p { class: "text-[10px] text-muted-foreground truncate",
                                                                    if let Some(ref n05) = hit_nip05 {
                                                                        "{n05}"
                                                                    } else {
                                                                        "{truncate_pubkey(&hit.pubkey.to_hex())}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if searching {
                                                div { class: "px-3 py-2 flex items-center gap-2 text-[11px] text-muted-foreground",
                                                    SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                                                    span { "Searching Nostr profiles…" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if !peers.read().is_empty() {
                            div { class: "space-y-2 pt-2",
                                for peer in peers.read().clone() {
                                    {
                                        let pk = peer.pubkey_hex.clone();
                                        let pk_rm = pk.clone();
                                        let prof = profiles::get_cached_profile_tracked(&pk);
                                        let name = prof
                                            .as_ref()
                                            .map(|p| p.get_display_name())
                                            .unwrap_or_else(|| truncate_pubkey(&pk));
                                        let pic = prof.as_ref().and_then(|p| p.picture.clone());
                                        rsx! {
                                            div {
                                                key: "peer-{pk}",
                                                class: "flex items-center justify-between gap-2 p-2.5 rounded-xl border border-border bg-card",
                                                div { class: "flex items-center gap-2.5 min-w-0",
                                                    UserAvatar {
                                                        picture: pic,
                                                        name: name.clone(),
                                                        class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                        author_pubkey: Some(pk.clone()),
                                                    }
                                                    div { class: "min-w-0",
                                                        p { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                                                        div { class: "flex items-center gap-1.5 text-[11px]",
                                                            match peer.kp_status {
                                                                None => rsx! {
                                                                    SpinnerIcon { class: "w-3 h-3 animate-spin text-muted-foreground".to_string() }
                                                                    span { class: "text-muted-foreground", "Checking KeyPackages…" }
                                                                },
                                                                Some(Ok(ref st)) if st.availability == PeerKpAvailability::Ready => rsx! {
                                                                    CheckCircleIcon { class: "w-3 h-3 text-emerald-500 shrink-0".to_string() }
                                                                    span { class: "text-emerald-600 dark:text-emerald-400 font-medium",
                                                                        if st.all_devices_pq && st.has_post_quantum {
                                                                            "PQ 0x0020 ready ({st.device_count} "
                                                                            if st.device_count == 1 { "device" } else { "devices" }
                                                                            ")"
                                                                        } else if st.has_post_quantum && st.device_count > 1 {
                                                                            "Classical 0x0001 fallback ({st.device_count} devices — mixed PQ support)"
                                                                        } else {
                                                                            "Classical 0x0001 ready ({st.device_count} "
                                                                            if st.device_count == 1 { "device" } else { "devices" }
                                                                            ")"
                                                                        }
                                                                    }
                                                                },
                                                                Some(Ok(ref st)) if st.availability == PeerKpAvailability::ObsoleteOnly => rsx! {
                                                                    span { class: "text-amber-600 dark:text-amber-400",
                                                                        "Only legacy/obsolete KeyPackages found — peer needs to update client"
                                                                    }
                                                                },
                                                                Some(Ok(ref st)) if st.availability == PeerKpAvailability::Incompatible => rsx! {
                                                                    span { class: "text-amber-600 dark:text-amber-400",
                                                                        "Incompatible KeyPackage ciphersuite or capabilities"
                                                                    }
                                                                },
                                                                Some(Ok(ref st)) if st.availability == PeerKpAvailability::LookupIncomplete => rsx! {
                                                                    span { class: "text-amber-600 dark:text-amber-400",
                                                                        "Peer relay lookup incomplete — check connectivity and retry"
                                                                    }
                                                                },
                                                                Some(Ok(_)) => rsx! {
                                                                    span { class: "text-amber-600 dark:text-amber-400",
                                                                        "No KeyPackages found yet"
                                                                    }
                                                                },
                                                                Some(Err(ref e)) => rsx! {
                                                                    span { class: "text-destructive truncate", "{e}" }
                                                                },
                                                            }
                                                        }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer shrink-0",
                                                    onclick: move |_| {
                                                        let mut next = peers.peek().clone();
                                                        next.retain(|p| p.pubkey_hex != pk_rm);
                                                        peers.set(next);
                                                    },
                                                    XIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Group details (name, description, custom relays)
                if is_group_mode {
                    ComposerCard {
                        div { class: "space-y-3",
                            ComposerField {
                                label: "Group Name".to_string(),
                                required: true,
                                input {
                                    r#type: "text",
                                    value: "{group_name}",
                                    placeholder: "e.g. Core Builders",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    oninput: move |e| group_name.set(e.value()),
                                }
                            }
                            ComposerField {
                                label: "Description".to_string(),
                                textarea {
                                    rows: "2",
                                    value: "{description}",
                                    placeholder: "Optional group description…",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    oninput: move |e| description.set(e.value()),
                                }
                            }
                            ComposerField {
                                label: "Group Relays (optional)".to_string(),
                                helper: Some("Leave blank to use your NIP-65 write relays, or enter wss:// URLs separated by spaces or commas.".to_string()),
                                input {
                                    r#type: "text",
                                    value: "{custom_relays}",
                                    placeholder: "wss://relay.example.com",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    oninput: move |e| custom_relays.set(e.value()),
                                }
                            }
                        }
                    }
                }

                // Disappearing timer (`0x8005`)
                ComposerCard {
                    div { class: "space-y-2.5",
                        div { class: "flex items-center gap-2 text-xs font-semibold text-foreground",
                            ClockIcon { class: "w-4 h-4 text-primary".to_string() }
                            span { "Disappearing Messages (0x8005)" }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Automatically expire new messages after a fixed window from their source epoch."
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for &(secs, label) in DISAPPEARING_PRESETS {
                                {
                                    let active = *disappearing_secs.read() == secs;
                                    rsx! {
                                        button {
                                            key: "new-ttl-{secs}",
                                            r#type: "button",
                                            class: if active {
                                                "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                            } else {
                                                "px-3 py-1.5 rounded-lg bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                                            },
                                            onclick: move |_| disappearing_secs.set(secs),
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center gap-1.5 text-[11px] text-emerald-600 dark:text-emerald-400 pt-1",
                            ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { "Post-quantum 0x0020 (MLKEM768-X25519 + ChaCha20-Poly1305 + SHA-384 + ML-DSA-44) is selected automatically when all members advertise PQ KeyPackages." }
                        }
                    }
                }
            }
        }
    }
}
