//! Public Chat Channel Room (`/chats/:channel_id`, NIP-28 Kind 40/41/42).
//!
//! Single unified `52px` frosted header (zero double header / zero double fetch),
//! room-relay lifecycle management, NIP-51 `kind:10005` Join/Leave, WoT message
//! filter toggle, Channel Info `Sheet`, creator `kind:41` Edit modal, and `ShareModal`.

use crate::components::composer::ComposerTagChips;
use crate::components::icons::{
    ArrowLeftIcon, CheckIcon, EditIcon, ExternalLinkIcon, GlobeIcon, HashIcon, InfoIcon, PlusIcon,
    ShareIcon, ShieldIcon,
};
use crate::components::live::channel_chat::ChannelChat;
use crate::components::{
    ArticleCoverUploader, ClientInitializing, Modal, ShareModal, ShareTarget, Sheet, SheetContent,
    SheetHeader, SheetSide, SheetTitle, UserAvatar, WotTogglePill,
};
use crate::hooks::{use_author_metadata, use_stale_guard, StaleGuard};
use crate::stores::nostr_client::{get_client, FetchProfile, CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::profiles;
use crate::stores::social::channel_store::{
    self, cache_channel, cache_channel_metadata, channel_creation_by_id_filter,
    channel_metadata_filter, compute_channel_target_relays, decode_channel_id,
    fetch_channel_events_with_relays, get_cached_channel, get_channel_effective_info_tracked,
    is_public_chat_joined_tracked, join_public_chat, leave_public_chat, parse_channel_creation,
    parse_channel_metadata, update_channel_metadata, Channel,
};
use crate::utils::{is_valid_http_url, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

fn release_and_cleanup_room_relays(relays: Vec<String>, task_name: &'static str) {
    if relays.is_empty() {
        return;
    }
    crate::stores::relay::room_relays::release_view_relays(&relays);
    crate::platform::spawn::spawn_forever_catch_unwind(task_name, async move {
        if let Some(client) = get_client() {
            crate::stores::relay::room_relays::cleanup_room_relays(&client, &relays).await;
        }
    });
}

async fn attach_and_retain_channel_relays(
    client: &nostr_sdk::client::Client,
    candidate_urls: &[String],
    request_guard: StaleGuard,
    stamp: u64,
    mut added_room_relays: Signal<Vec<String>>,
) {
    let capped = compute_channel_target_relays(candidate_urls, &[], &[]);
    if capped.is_empty() {
        return;
    }
    let membership = crate::stores::relay::ensure_room_relays(client, &capped).await;
    if membership.newly_added.is_empty() {
        return;
    }
    if request_guard.is_stale(stamp) || dioxus::core::Runtime::try_current().is_none() {
        crate::stores::relay::room_relays::cleanup_room_relays(client, &membership.newly_added)
            .await;
        return;
    }
    let Ok(mut tracked) = added_room_relays.try_write() else {
        crate::stores::relay::room_relays::cleanup_room_relays(client, &membership.newly_added)
            .await;
        return;
    };
    let mut newly_tracked = Vec::new();
    for url in membership.newly_added {
        if !tracked.contains(&url) {
            tracked.push(url.clone());
            newly_tracked.push(url);
        }
    }
    drop(tracked);
    if !newly_tracked.is_empty() {
        crate::stores::relay::room_relays::retain_view_relays(&newly_tracked);
    }
}

#[component]
pub fn ChatDetail(channel_id: String) -> Element {
    rsx! {
        for channel_id in std::iter::once(channel_id) {
            ChatWorkspace {
                key: "{channel_id}",
                channel_id,
                embedded: false,
            }
        }
    }
}

/// Reusable NIP-28 public channel workspace hosted either full-screen (`ChatDetail`)
/// or embedded inside the unified `/dms` inbox (`ChatWorkspaceEmbedded`).
#[component]
pub fn ChatWorkspace(
    channel_id: String,
    #[props(default = false)] embedded: bool,
) -> Element {
    let toast = consume_toast();
    let mut channel_info: Signal<Option<Channel>> = use_signal(|| None);
    let mut loading = use_signal(|| true);
    let mut wot_only = use_signal(|| false);
    let mut show_info_sheet = use_signal(|| false);
    let mut show_edit_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut toggling_join = use_signal(|| false);
    let mut added_room_relays: Signal<Vec<String>> = use_signal(Vec::new);
    let mut active_channel_relays: Signal<Vec<String>> = use_signal(Vec::new);

    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let request_guard = use_stale_guard();

    // Clean up any temporarily attached room relays when navigating away.
    use_drop(move || {
        let to_clean = added_room_relays
            .try_write()
            .ok()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_else(|| {
                added_room_relays
                    .try_peek()
                    .ok()
                    .map(|r| r.clone())
                    .unwrap_or_default()
            });
        release_and_cleanup_room_relays(to_clean, "chat_room_relays_cleanup");
    });

    // Load channel kind:40 + kind:41 metadata and attach relay hints / channel relays
    use_effect(use_reactive(
        (&channel_id, &client_ready),
        move |(cid, ready)| {
            if !ready {
                return;
            }
            let stamp = request_guard.bump();
            let prev_relays = added_room_relays
                .try_write()
                .ok()
                .map(|mut w| std::mem::take(&mut *w))
                .unwrap_or_default();
            release_and_cleanup_room_relays(prev_relays, "chat_room_relays_switch_cleanup");
            active_channel_relays.set(Vec::new());

            spawn(async move {
                loading.set(true);
                channel_info.set(None);

                let (event_id, relay_hints) = match decode_channel_id(&cid) {
                    Ok(v) => v,
                    Err(e) => {
                        log::error!("Failed to decode channel ID: {e}");
                        if !request_guard.is_stale(stamp) {
                            loading.set(false);
                        }
                        return;
                    }
                };

                // Attach nevent relay hints if provided and retain them against gossip sweep
                let mut relay_urls: Vec<String> =
                    relay_hints.iter().map(|r| r.to_string()).collect();
                if !relay_urls.is_empty()
                    && let Some(client) = get_client()
                {
                    attach_and_retain_channel_relays(
                        &client,
                        &relay_urls,
                        request_guard,
                        stamp,
                        added_room_relays,
                    )
                    .await;
                    if request_guard.is_stale(stamp) {
                        return;
                    }
                    active_channel_relays
                        .set(compute_channel_target_relays(&relay_urls, &[], &[]));
                }

                let hex_id = event_id.to_hex();
                let mut loaded_channel = get_cached_channel(&hex_id);
                if loaded_channel.is_none()
                    && let Ok(events) = fetch_channel_events_with_relays(
                        channel_creation_by_id_filter(event_id),
                        &relay_urls,
                        FetchProfile::Std,
                    )
                    .await
                    && !request_guard.is_stale(stamp)
                    && let Some(ev) = events.first()
                    && let Some(ch) = parse_channel_creation(ev)
                {
                    cache_channel(ch.clone());
                    loaded_channel = Some(ch);
                }

                if request_guard.is_stale(stamp) {
                    return;
                }

                if let Some(ref ch) = loaded_channel {
                    channel_info.set(Some(ch.clone()));

                    // Connect channel's declared relays via room_relays and retain them
                    for r in &ch.relays {
                        if !relay_urls.contains(r) {
                            relay_urls.push(r.clone());
                        }
                    }
                    if !ch.relays.is_empty()
                        && let Some(client) = get_client()
                    {
                        attach_and_retain_channel_relays(
                            &client,
                            &ch.relays,
                            request_guard,
                            stamp,
                            added_room_relays,
                        )
                        .await;
                        if request_guard.is_stale(stamp) {
                            return;
                        }
                    }
                    active_channel_relays
                        .set(compute_channel_target_relays(&relay_urls, &ch.relays, &[]));

                    // Fetch latest creator-signed kind:41 metadata from both pool & channel relays
                    if let Ok(events) = fetch_channel_events_with_relays(
                        channel_metadata_filter(event_id),
                        &relay_urls,
                        FetchProfile::Ui,
                    )
                    .await
                        && !request_guard.is_stale(stamp)
                    {
                        let newest = events
                            .iter()
                            .filter_map(|e| parse_channel_metadata(e, &ch.pubkey))
                            .max_by_key(|m| m.updated_at);
                        if let Some(meta) = newest {
                            let meta_relays = meta.relays.clone();
                            cache_channel_metadata(meta);
                            if !meta_relays.is_empty() {
                                for r in &meta_relays {
                                    if !relay_urls.contains(r) {
                                        relay_urls.push(r.clone());
                                    }
                                }
                                if let Some(client) = get_client() {
                                    attach_and_retain_channel_relays(
                                        &client,
                                        &meta_relays,
                                        request_guard,
                                        stamp,
                                        added_room_relays,
                                    )
                                    .await;
                                    if request_guard.is_stale(stamp) {
                                        return;
                                    }
                                }
                                active_channel_relays.set(compute_channel_target_relays(
                                    &relay_urls,
                                    &meta_relays,
                                    &[],
                                ));
                            }
                        }
                    }
                }

                if !request_guard.is_stale(stamp) {
                    loading.set(false);
                }
            });
        },
    ));

    // Hydrate NIP-28 client-side moderation lists (`kind:43`/`kind:44`) whenever
    // the client and signer are ready (including post-mount login transitions).
    use_effect(use_reactive(
        (&client_ready, &has_signer),
        move |(ready, signed_in)| {
            if !ready || !signed_in {
                return;
            }
            spawn(async move {
                channel_store::fetch_channel_moderation_lists().await;
            });
        },
    ));

    let loaded_ch = if client_ready {
        channel_info.read().clone()
    } else {
        None
    };
    let creator_pk = loaded_ch
        .as_ref()
        .map(|c| c.pubkey.clone())
        .unwrap_or_default();
    let creator_meta = use_author_metadata(creator_pk.clone());

    if !client_ready {
        return rsx! { ClientInitializing {} };
    }

    let decoded = decode_channel_id(&channel_id).ok();
    let hex_channel_id = decoded.as_ref().map(|(eid, _)| eid.to_hex());

    let info = loaded_ch
        .as_ref()
        .map(get_channel_effective_info_tracked)
        .unwrap_or_default();
    let (ch_name, ch_about, ch_picture, ch_relays, ch_categories) = (
        info.name,
        info.about,
        info.picture,
        info.relays,
        info.categories,
    );
    let display_name = ch_name.unwrap_or_else(|| {
        if *loading.read() {
            "Loading channel…".to_string()
        } else {
            "Public Channel".to_string()
        }
    });
    let valid_pic = ch_picture
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();

    let creator_name = creator_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&creator_pk));
    let creator_pic = creator_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone())
        .filter(|u| is_valid_http_url(u));

    let is_creator = has_signer
        && !creator_pk.is_empty()
        && crate::stores::auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&creator_pk));

    let is_joined = hex_channel_id
        .as_deref()
        .is_some_and(is_public_chat_joined_tracked);

    let hex_for_join = hex_channel_id.clone();
    let relay_hint_join = ch_relays.first().cloned();
    let nevent_hint_urls: Vec<String> = decoded
        .as_ref()
        .map(|(_, hints)| hints.iter().map(|r| r.to_string()).collect())
        .unwrap_or_default();
    let mut merged_declared_relays = active_channel_relays.read().clone();
    merged_declared_relays.extend(ch_relays.iter().cloned());
    let channel_relays_for_chat =
        compute_channel_target_relays(&nevent_hint_urls, &merged_declared_relays, &[]);

    let root_height_cls = if embedded {
        "flex flex-col flex-1 min-h-0 bg-background"
    } else {
        "flex flex-col h-dynamic-screen pb-mobile-shell lg:pb-0 bg-background"
    };

    rsx! {
        div { class: "{root_height_cls}",
            // Single unified 52px frosted header (Design System §8A)
            header { class: "shrink-0 sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "px-3 sm:px-4 h-[52px] flex items-center justify-between gap-2",
                    // Left: back button (full screen) + channel avatar + name
                    div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                        if !embedded {
                            Link {
                                to: crate::route_paths::chats(),
                                aria_label: "Back to Chats",
                                class: "p-2 -ml-1 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                                ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        if let Some(ref pic) = valid_pic {
                            img {
                                src: "{pic}",
                                class: "w-8 h-8 rounded-xl object-cover shrink-0 bg-muted",
                                alt: "{display_name}",
                            }
                        } else {
                            div { class: "w-8 h-8 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                                HashIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "min-w-0 text-left flex-1 cursor-pointer group",
                            onclick: move |_| show_info_sheet.set(true),
                            h1 { class: "text-sm sm:text-base font-bold text-foreground group-hover:text-blue-600 dark:group-hover:text-blue-400 transition truncate leading-tight",
                                "{display_name}"
                            }
                            if let Some(ref about) = ch_about {
                                p { class: "text-[11px] text-muted-foreground truncate leading-tight", "{about}" }
                            }
                        }
                    }

                    // Right: Open full view (embedded), Join/Leave, WoT filter, Share, Info
                    div { class: "flex items-center gap-1 shrink-0",
                        if embedded {
                            Link {
                                to: crate::route_paths::chat_detail(&channel_id),
                                title: "Open full view",
                                aria_label: "Open channel full screen",
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                ExternalLinkIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        if has_signer && hex_channel_id.is_some() {
                            button {
                                r#type: "button",
                                disabled: *toggling_join.read(),
                                class: if is_joined {
                                    "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 border border-emerald-500/30 hover:bg-emerald-500/20 transition cursor-pointer disabled:opacity-50"
                                } else {
                                    "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium bg-blue-500 hover:bg-blue-600 text-white transition cursor-pointer disabled:opacity-50"
                                },
                                onclick: move |_| {
                                    if *toggling_join.peek() {
                                        return;
                                    }
                                    let Some(cid) = hex_for_join.clone() else { return };
                                    let hint = relay_hint_join.clone();
                                    let was_joined = is_joined;
                                    let toast_c = toast;
                                    toggling_join.set(true);
                                    spawn(async move {
                                        let res = if was_joined {
                                            leave_public_chat(&cid).await
                                        } else {
                                            join_public_chat(&cid, hint.as_deref()).await
                                        };
                                        toggling_join.set(false);
                                        match res {
                                            Ok(()) => toast_c.success(
                                                if was_joined {
                                                    "Left channel".to_string()
                                                } else {
                                                    "Joined channel".to_string()
                                                },
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            ),
                                            Err(e) => toast_c.error(
                                                e,
                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                            ),
                                        }
                                    });
                                },
                                if is_joined {
                                    CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { class: "hidden sm:inline", "Joined" }
                                } else {
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Join" }
                                }
                            }
                        }

                        WotTogglePill {
                            active: *wot_only.read(),
                            compact: true,
                            on_toggle: move |_| {
                                let next = !*wot_only.peek();
                                wot_only.set(next);
                            },
                        }

                        if loaded_ch.is_some() {
                            button {
                                r#type: "button",
                                aria_label: "Share channel",
                                title: "Share channel",
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_share_modal.set(true),
                                ShareIcon { class: "w-4 h-4".to_string() }
                            }
                        }

                        button {
                            r#type: "button",
                            aria_label: "Channel info",
                            title: "Channel info & settings",
                            class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| show_info_sheet.set(true),
                            InfoIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            // Chat stream (single header, single fetch)
            if let Some(ref hex_id) = hex_channel_id {
                ChannelChat {
                    channel_id: hex_id.clone(),
                    show_header: false,
                    wot_only: *wot_only.read(),
                    prefetched_channel: loaded_ch.clone(),
                    channel_relays: channel_relays_for_chat,
                }
            } else {
                div { class: "flex-1 flex flex-col items-center justify-center text-muted-foreground p-6 text-center",
                    p { class: "text-sm font-semibold text-foreground", "Invalid channel ID" }
                    p { class: "text-xs mt-1", "Check the link or browse available public rooms." }
                    Link {
                        to: crate::route_paths::chats(),
                        class: "mt-4 px-4 py-2 rounded-xl bg-blue-500 text-white text-xs font-medium",
                        "Back to Chats"
                    }
                }
            }

            // Channel Info Sheet
            if *show_info_sheet.read() {
                Sheet {
                    open: *show_info_sheet.read(),
                    on_open_change: move |open: bool| show_info_sheet.set(open),
                    SheetContent {
                        side: SheetSide::Right,
                        class: Some("w-full max-w-md overflow-y-auto scrollbar-minimal".to_string()),
                        SheetHeader {
                            SheetTitle { "Channel Info" }
                        }
                        div { class: "p-4 space-y-4",
                        div { class: "flex items-center gap-3",
                            if let Some(ref pic) = valid_pic {
                                img {
                                    src: "{pic}",
                                    class: "w-14 h-14 rounded-2xl object-cover bg-muted shrink-0",
                                    alt: "{display_name}",
                                }
                            } else {
                                div { class: "w-14 h-14 rounded-2xl bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                                    HashIcon { class: "w-7 h-7".to_string() }
                                }
                            }
                            div { class: "min-w-0 flex-1",
                                h2 { class: "text-base font-bold text-foreground truncate", "{display_name}" }
                                if !creator_pk.is_empty() {
                                    Link {
                                        to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&creator_pk))),
                                        class: "inline-flex items-center gap-1.5 mt-1 text-xs text-muted-foreground hover:text-foreground",
                                        UserAvatar {
                                            picture: creator_pic.clone(),
                                            name: creator_name.clone(),
                                            class: "w-4 h-4 rounded-full overflow-hidden".to_string(),
                                            disc_class: "bg-primary/15 text-primary text-[9px] font-semibold".to_string(),
                                            alt: creator_name.clone(),
                                        }
                                        span { "Created by {creator_name}" }
                                    }
                                }
                            }
                        }

                        if let Some(ref about) = ch_about {
                            p { class: "text-sm text-muted-foreground leading-relaxed", "{about}" }
                        }

                        if !ch_categories.is_empty() {
                            div { class: "space-y-1.5",
                                p { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wide", "Topics" }
                                div { class: "flex flex-wrap gap-1.5",
                                    for cat in ch_categories.iter() {
                                        span {
                                            key: "info-cat-{cat}",
                                            class: "px-2.5 py-0.5 rounded-full bg-muted text-xs font-medium text-foreground",
                                            "#{cat}"
                                        }
                                    }
                                }
                            }
                        }

                        if !ch_relays.is_empty() {
                            div { class: "space-y-1.5",
                                p { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wide", "Recommended Relays" }
                                div { class: "space-y-1",
                                    for r in ch_relays.iter() {
                                        div {
                                            key: "info-relay-{r}",
                                            class: "flex items-center gap-2 px-3 py-1.5 rounded-xl bg-muted/50 text-xs font-mono text-muted-foreground truncate",
                                            GlobeIcon { class: "w-3.5 h-3.5 shrink-0 text-blue-500".to_string() }
                                            span { class: "truncate", "{r}" }
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "p-3 rounded-xl bg-muted/40 border border-border/60 text-xs text-muted-foreground flex items-start gap-2",
                            ShieldIcon { class: "w-4 h-4 text-blue-500 shrink-0 mt-0.5".to_string() }
                            p {
                                "NIP-28 rooms are open and unmoderated on relays. Use WoT filtering or hide/mute actions on individual messages. For server-moderated rooms, try "
                                Link {
                                    to: crate::route_paths::groups(),
                                    class: "font-semibold text-blue-600 dark:text-blue-400 hover:underline",
                                    "NIP-29 Groups"
                                }
                                "."
                            }
                        }

                        if is_creator && loaded_ch.is_some() {
                            button {
                                r#type: "button",
                                class: "w-full py-2.5 px-4 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-sm font-medium inline-flex items-center justify-center gap-2 transition cursor-pointer",
                                onclick: move |_| {
                                    show_info_sheet.set(false);
                                    show_edit_modal.set(true);
                                },
                                EditIcon { class: "w-4 h-4".to_string() }
                                span { "Edit Channel Metadata (NIP-28)" }
                            }
                        }
                    }
                    }
                }
            }

            // Creator kind:41 Edit Metadata Modal
            if *show_edit_modal.read()
                && let Some(ref ch) = loaded_ch
            {
                EditChannelMetadataModal {
                    channel: ch.clone(),
                    initial_name: display_name.clone(),
                    initial_about: ch_about.clone().unwrap_or_default(),
                    initial_picture: ch_picture.clone().unwrap_or_default(),
                    initial_relays: ch_relays.clone(),
                    initial_categories: ch_categories.clone(),
                    on_close: move |_| show_edit_modal.set(false),
                }
            }

            // Share Modal
            if *show_share_modal.read()
                && let Some(ref ch) = loaded_ch
            {
                ShareModal {
                    target: ShareTarget::event(&ch.event, None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }
        }
    }
}

#[component]
fn EditChannelMetadataModal(
    channel: Channel,
    initial_name: String,
    initial_about: String,
    initial_picture: String,
    initial_relays: Vec<String>,
    initial_categories: Vec<String>,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let open = use_signal(|| true);
    let mut name = use_signal(|| initial_name);
    let mut about = use_signal(|| initial_about);
    let picture = use_signal(|| initial_picture);
    let mut relays_text = use_signal(|| initial_relays.join("\n"));
    let categories = use_signal(|| initial_categories);
    let mut saving = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);

    let ch_id_hex = channel.id.clone();

    rsx! {
        Modal {
            open,
            title: Some("Edit Channel Metadata".to_string()),
            on_close: move |_| on_close.call(()),
            div { class: "p-5 space-y-4 max-w-lg w-full",

                if let Some(ref err) = *error_msg.read() {
                    div { class: "p-2.5 rounded-xl bg-destructive/10 border border-destructive/30 text-xs text-destructive",
                        "{err}"
                    }
                }

                div { class: "space-y-3",
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Channel Name" }
                        input {
                            r#type: "text",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{name}",
                            disabled: *saving.read(),
                            oninput: move |e| name.set(e.value()),
                        }
                    }

                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Description" }
                        textarea {
                            rows: "3",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-y",
                            value: "{about}",
                            disabled: *saving.read(),
                            oninput: move |e| about.set(e.value()),
                        }
                    }

                    ArticleCoverUploader {
                        cover_url: picture,
                        label: "Channel Picture".to_string(),
                        show_url_input: true,
                    }

                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Topics (#tags)" }
                        ComposerTagChips {
                            tags: categories,
                            placeholder: "Add topic…".to_string(),
                            disabled: *saving.read(),
                        }
                    }

                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Recommended Relays (one wss:// URL per line)" }
                        textarea {
                            rows: "2",
                            class: "w-full px-3 py-2 text-xs font-mono rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-y",
                            placeholder: "wss://relay.damus.io",
                            value: "{relays_text}",
                            disabled: *saving.read(),
                            oninput: move |e| relays_text.set(e.value()),
                        }
                    }
                }

                div { class: "flex items-center justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-xl border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        {tr("common.cancel")}
                    }
                    button {
                        r#type: "button",
                        disabled: *saving.read() || name.read().trim().is_empty(),
                        class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            if *saving.peek() {
                                return;
                            }
                            let Ok(eid) = nostr::event::EventId::from_hex(&ch_id_hex) else {
                                error_msg.set(Some("Invalid channel ID".to_string()));
                                return;
                            };
                            let n = name.peek().trim().to_string();
                            let a = about.peek().trim().to_string();
                            let p = picture.peek().trim().to_string();
                            let relays: Vec<String> = relays_text
                                .peek()
                                .lines()
                                .map(|l| l.trim().to_string())
                                .filter(|l| !l.is_empty())
                                .collect();
                            let cats = categories.peek().clone();
                            let hint = relays.first().cloned();
                            let toast_c = toast;
                            saving.set(true);
                            error_msg.set(None);
                            spawn(async move {
                                match update_channel_metadata(
                                    eid,
                                    hint.as_deref(),
                                    &n,
                                    &a,
                                    &p,
                                    &relays,
                                    &cats,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        saving.set(false);
                                        toast_c.success(
                                            "Channel updated".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                        on_close.call(());
                                    }
                                    Err(err) => {
                                        saving.set(false);
                                        error_msg.set(Some(err));
                                    }
                                }
                            });
                        },
                        if *saving.read() { "Saving…" } else { "Save Changes" }
                    }
                }
            }
        }
    }
}
