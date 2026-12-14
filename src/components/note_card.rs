use crate::components::SensitiveGuard;
use crate::components::UserAvatar;
use crate::components::icons::{
    BlueskyIcon, BookmarkIcon, ExternalLinkIcon, GlobeIcon, LockIcon, MastodonIcon, MessageCircleIcon,
    Repeat2Icon, RssIcon, ZapIcon,
};
use crate::components::{
    ConfirmModal, EditStatus, ExternalContentList, HiddenPostBanner, NoteMenu, ReactionButton,
    ReplyComposer, RichContent, ZapModal,
};
use crate::hooks::use_reaction::{reaction_emoji_from_counts, use_reaction_with_batch};
use crate::hooks::{use_content_filter, ReactionEmoji, UseReaction};
use crate::hooks::use_global_interaction::{get_global_interaction, UseGlobalInteraction};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::bookmarks;
use crate::stores::edit_cache;
use crate::stores::nostr_client::{delete_repost, publish_repost, HAS_SIGNER};
use crate::utils::{
    format_relative_time_or, format_sats_compact, is_valid_http_url, nip48, nip73, truncate_pubkey,
};
use crate::utils::nip36;
use dioxus::prelude::*;
use nostr::nips::nip48::Protocol;
use nostr::nips::nip19::Nip19Event;
use nostr_sdk::prelude::{Event as NostrEvent, Kind, PublicKey, Timestamp, ToBech32};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[cfg(feature = "web")]
use dioxus::web::WebEventExt;


/// Modal/action state for a note card. Module-scoped so the extracted
/// `NoteActionBar` leaf can share the signal type with the card body.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum NoteModal {
    #[default]
    None,
    Reply,
    Zap,
    RepostMenu,
    UndoRepostConfirm,
}

#[component]
pub fn NoteCard(
    #[props(into)] event: Rc<NostrEvent>,
    #[props(default = None)] repost_info: Option<(PublicKey, Timestamp)>,
    #[props(default = 0)] repost_others_count: usize,
    /// Batch-fetched interaction counts, passed as a prop (memoized). When
    /// supplied, the card copies counts into its local action signals via a
    /// card-scope effect. Prefer `counts_signal` for large feed lists: it
    /// keeps the counts read out of every parent's render scope.
    #[props(default = None)] precomputed_counts: Option<InteractionCounts>,
    /// Counts map signal (e.g. the home feed's `interaction_counts`). When
    /// supplied, `precomputed_counts` is ignored and count propagation is
    /// handled by a `NoteCountsSync` leaf inside this card: count writes then
    /// re-render only that leaf (plus the `NoteActionBar` leaf), never this
    /// card's body. Signal props compare by handle identity, so passing the
    /// map through intermediate components (e.g. `FeedListBody`) never
    /// re-renders them.
    #[props(default = None)] counts_signal: Option<Signal<HashMap<String, InteractionCounts>>>,
    #[props(default = true)] collapsible: bool,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default = None)] on_reply: Option<EventHandler<NostrEvent>>,
    #[props(default = None)] root_event: Option<NostrEvent>,
) -> Element {
    let author_pubkey = event.pubkey.to_string();
    let author_pubkey_like = author_pubkey.clone();
    let author_pubkey_for_fetch = author_pubkey.clone();
    let content = event.content.clone();
    let created_at = event.created_at;
    let event_id = event.id.to_string();
    let event_id_like = event_id.clone();
    let event_id_counts = event_id.clone();
    let event_id_sync = event_id.clone();
    let mut is_reposting = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut user_repost_id = use_signal(|| None::<String>);
    let mut active_modal = use_signal(NoteModal::default);
    let mut is_zapped = use_signal(|| false);
    let is_bookmarking = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let reaction = use_reaction_with_batch(
        event_id_like.clone(),
        author_pubkey_like.clone(),
        precomputed_counts.as_ref(),
        precomputed_counts.is_some() || counts_signal.is_some(),
    );
    // Author + reposter metadata.
    //
    // Both signals are *seeded* from PROFILE_CACHE at mount — an untracked
    // peek inside the signal initializer, so the first paint already carries
    // cached metadata and nothing is written during render — and updated by
    // the effects below when the cache content changes. The effects, not
    // this card body, subscribe to `PROFILE_CACHE_VERSION`: a body-level
    // read re-ran every mounted card on every profile insert, and the old
    // `use_memo` closures additionally called `author_metadata.set` /
    // `queue_profile_request` (itself a signal write) during render.
    let author_pk_for_seed = event.pubkey;
    let mut author_metadata = use_signal(move || {
        crate::stores::profiles::get_profile(&author_pk_for_seed.to_string())
    });
    let repost_info_for_seed = repost_info;
    let mut reposter_metadata = use_signal(move || {
        repost_info_for_seed
            .and_then(|(pk, _)| crate::stores::profiles::get_profile(&pk.to_string()))
    });

    // Author metadata: O(1) per-pubkey reactive subscription via PROFILE_REGISTRY
    // (re-runs ONLY when this author's profile changes, never on unrelated profile inserts).
    use_effect(use_reactive(
        &author_pubkey_for_fetch,
        move |pk: String| {
            if let Some(p) = crate::stores::profiles::get_profile_tracked(&pk) {
                if *author_metadata.peek() != Some(p.clone()) {
                    author_metadata.set(Some(p.clone()));
                }
                if !crate::stores::profiles::metadata_has_identity(&p) {
                    crate::stores::profiles::queue_profile_request(pk);
                }
            } else {
                crate::stores::profiles::queue_profile_request(pk);
            }
        },
    ));

    // Reposter metadata: same O(1) per-pubkey reactive subscription.
    let reposter_pk = repost_info.as_ref().map(|(pk, _)| pk.to_string());
    use_effect(use_reactive(
        &reposter_pk,
        move |pk_opt: Option<String>| {
            let Some(pk) = pk_opt else {
                let had_metadata = reposter_metadata.peek().is_some();
                if had_metadata {
                    reposter_metadata.set(None);
                }
                return;
            };
            if let Some(p) = crate::stores::profiles::get_profile_tracked(&pk) {
                if *reposter_metadata.peek() != Some(p.clone()) {
                    reposter_metadata.set(Some(p.clone()));
                }
                if !crate::stores::profiles::metadata_has_identity(&p) {
                    crate::stores::profiles::queue_profile_request(pk);
                }
            } else {
                crate::stores::profiles::queue_profile_request(pk);
            }
        },
    ));

    // Enqueue ALL pubkeys from this event (author + p-tags + content mentions)
    // ONCE per mounted event (keyed on event.id, NOT PROFILE_CACHE_VERSION!).
    let event_for_extract = Rc::clone(&event);
    let event_id_for_extract = event.id;
    use_effect(use_reactive(&event_id_for_extract, move |_| {
        for pk in
            crate::utils::profile_prefetch::extract_all_pubkeys_from_event(&event_for_extract)
        {
            match crate::stores::profiles::get_profile(&pk) {
                Some(p) => {
                    if !crate::stores::profiles::metadata_has_identity(&p) {
                        crate::stores::profiles::queue_profile_request(pk);
                    }
                }
                None => crate::stores::profiles::queue_profile_request(pk),
            }
        }
    }));
    // Count propagation, two paths:
    //
    // * `counts_signal` (large feed lists): a `NoteCountsSync` leaf below
    //   owns the map→signal copy so count writes never re-run this body.
    // * `precomputed_counts` prop (embedded/thread surfaces): card-scope
    //   effect below, unchanged.
    let signal_fed = counts_signal.is_some();
    // R4 review: ratchet only until the first counts row paints; accept
    // later rows verbatim. A permanent ratchet fights the viewer's
    // relay-truth replace (deletions / un-likes converge counts DOWNWARD
    // in the very maps that feed `precomputed_counts`), leaving the
    // visible badge stuck above the signal forever.
    let mut counts_painted = use_signal(|| false);
    use_effect(use_reactive(
        &precomputed_counts,
        move |counts_opt| {
            if signal_fed {
                return;
            }
            if let Some(counts) = counts_opt {
                if *counts_painted.peek() {
                    // Post-first-paint: track the incoming row verbatim —
                    // the source map's merge policy (relay-truth replace
                    // + max-merge elsewhere) already suppresses spurious
                    // dips, so any lowering reaching us here is intended.
                    reply_count.set(counts.replies);
                    repost_count.set(counts.reposts);
                    zap_amount_sats.set(counts.zap_amount_sats);
                } else {
                    // Monotonic until the first paint: every count source
                    // is an under-count of relay reality, so a later
                    // (possibly thinner) batch row must never lower an
                    // already-painted number — the count badge flicker
                    // (1 → 0 while the reply renders below).
                    if counts.replies > *reply_count.peek() {
                        reply_count.set(counts.replies);
                    }
                    if counts.reposts > *repost_count.peek() {
                        repost_count.set(counts.reposts);
                    }
                    if counts.zap_amount_sats > *zap_amount_sats.peek() {
                        zap_amount_sats.set(counts.zap_amount_sats);
                    }
                    counts_painted.set(true);
                }
                // User-state prefers an explicit `Some` (including
                // `Some(false)` unlikes); a `None` (unchecked) must not
                // wipe optimistic in-flight state.
                if let Some(v) = counts.user_reposted {
                    is_reposted.set(v);
                }
                if let Some(id) = counts.user_repost_id.clone() {
                    user_repost_id.set(Some(id));
                }
                if let Some(v) = counts.user_zapped {
                    is_zapped.set(v);
                }
            }
        },
    ));
    let has_precomputed = precomputed_counts.is_some();
    let event_id_for_global = event_id.clone();
    use_effect(use_reactive(
        &(event_id_counts, has_precomputed),
        move |(event_id_for_counts, has_precomputed)| {
            if signal_fed || has_precomputed {
                return;
            }
            if let Some(global_counts) = get_global_interaction(&event_id_for_counts) {
                reply_count.set(global_counts.replies);
                repost_count.set(global_counts.reposts);
                zap_amount_sats.set(global_counts.zap_amount_sats);
                is_reposted.set(global_counts.user_reposted.unwrap_or(false));
                user_repost_id.set(global_counts.user_repost_id.clone());
                is_zapped.set(global_counts.user_zapped.unwrap_or(false));
            } else {
                // Zero-fallback for cards with no counts data. Spare the
                // optimistic repost state while it is live (`is_reposting`
                // / `user_repost_id` set): the counts map is extended for
                // OTHER ids as flushes land, which re-runs this effect for
                // every signal-absent card — wiping `user_repost_id` here
                // breaks the undo-repost flow (R2 review; mirrors how the
                // signal-fed branch spares `is_liked`/`like_count`).
                reply_count.set(0);
                zap_amount_sats.set(0);
                is_zapped.set(false);
                if !*is_reposting.peek() && user_repost_id.peek().is_none() {
                    repost_count.set(0);
                    is_reposted.set(false);
                    user_repost_id.set(None);
                }
            }
        },
    ));
    let content_filter = use_content_filter(
        event_id.clone(),
        author_pubkey.clone(),
        content.clone(),
        event
            .tags
            .iter()
            .filter(|tag| tag.kind() == "t")
            .filter_map(|tag| tag.content().map(|s| s.to_string()))
            .collect(),
        cached_muted_posts.clone(),
        cached_blocked_users.clone(),
        cached_muted_words.clone(),
    );
    let timestamp = format_relative_time_or(created_at.as_secs(), "just now");
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let username = author_metadata
        .read()
        .as_ref()
        .and_then(|m| {
            m.name
                .as_ref()
                .filter(|n| !n.trim().is_empty())
                .cloned()
        })
        .unwrap_or_else(|| {
            if let Ok(pk) = PublicKey::from_hex(&author_pubkey) {
                match pk.to_bech32() {
                    Ok(npub) => {
                        if npub.len() > 18 {
                            format!(
                                "{}...{}",
                                crate::utils::format::safe_slice(&npub, 12),
                                npub.get(npub.len().saturating_sub(6)..).unwrap_or("")
                            )
                        } else {
                            npub
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "Failed to encode pubkey to bech32: {}, using hex fallback",
                            e
                        );
                        truncate_pubkey(&author_pubkey)
                    }
                }
            } else {
                "unknown".to_string()
            }
        });
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let reposter_display_info = repost_info.map(|(reposter_pubkey, repost_timestamp)| {
        let reposter_pubkey_str = reposter_pubkey.to_string();
        let reposter_display = reposter_metadata
            .read()
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(&reposter_pubkey_str));
        let repost_time = format_relative_time_or(repost_timestamp.as_secs(), "just now");
        (reposter_pubkey_str, reposter_display, repost_time)
    });
    let nav = use_navigator();
    let event_id_nav = event_id.clone();
    let is_hidden = content_filter.hidden();
    rsx! {
        UseGlobalInteraction { event_id: event_id_for_global }
        if let Some(counts_sig) = counts_signal {
            NoteCountsSync {
                event_id: event_id_sync.clone(),
                counts: counts_sig,
                reply_count,
                repost_count,
                zap_amount_sats,
                is_reposted,
                user_repost_id,
                is_zapped,
                is_liked: reaction.is_liked,
                like_count: reaction.like_count,
                user_reaction: reaction.user_reaction,
            }
        }
        article {
            "data-event-id": "{event.id}",
            class: "border-b border-border p-4 hover:bg-accent/50 transition-colors cursor-pointer",
            onclick: move |_evt: MouseEvent| {
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::INTERACTIVE_ELEMENT_SELECTOR,
                    ) {
                        return;
                    }
                }
                if !is_hidden {
                    nav.push(Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::note_route_id(&event_id_nav, Some(&author_pubkey)),
                    });
                }
            },
            if is_hidden {
                if let Some(reason) = content_filter.hidden_reason() {
                    HiddenPostBanner {
                        reason,
                        on_show: EventHandler::new(move |_| content_filter.show_anyway()),
                    }
                }
            } else {
                if let Some((reposter_pubkey_str, reposter_display, repost_time)) = &reposter_display_info {
                    div { class: "flex items-center gap-2 text-sm text-muted-foreground mb-2",
                        Repeat2Icon { class: "w-4 h-4" }
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(reposter_pubkey_str),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            class: "hover:underline font-medium text-muted-foreground",
                            if repost_others_count == 0 {
                                "{reposter_display} reposted"
                            } else if repost_others_count == 1 {
                                "{reposter_display} & 1 other reposted"
                            } else {
                                "{reposter_display} & {repost_others_count} others reposted"
                            }
                        }
                        span { "·" }
                        span { "{repost_time}" }
                    }
                }
                div { class: "flex gap-3",
                    div { class: "shrink-0",
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                            },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            UserAvatar {
                                picture: profile_picture.clone(),
                                name: display_name.clone(),
                                class: "w-12 h-12 rounded-full".to_string(),
                                disc_class: "bg-gradient-to-br from-blue-400 to-purple-500 text-white font-bold text-lg".to_string(),
                                alt: "Profile picture".to_string(),
                                author_pubkey: Some(author_pubkey.clone()),
                            }
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "flex items-start justify-between gap-2 mb-1",
                            div { class: "flex items-center gap-2 flex-wrap",
                                Link {
                                    to: Route::AddressViewer {
                                        address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                                    },
                                    onclick: move |e: MouseEvent| e.stop_propagation(),
                                    class: "font-bold hover:underline",
                                    "{display_name}"
                                }
                                span { class: "text-muted-foreground text-sm", "@{username}" }
                                span { class: "text-muted-foreground text-sm", "·" }
                                span { class: "text-muted-foreground text-sm", "{timestamp}" }
                                {
                                    if event.is_protected() {
                                        rsx! {
                                            span { class: "text-muted-foreground text-sm", "·" }
                                            span {
                                                class: "inline-flex items-center text-muted-foreground",
                                                title: "Protected — only the author can publish to relays",
                                                LockIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                                {
                                    if let Some(bits) = nostrblue_protocol::nip13_policy::verified_pow_difficulty(&event).filter(|&b| b >= 8) {
                                        rsx! {
                                            span { class: "text-muted-foreground text-sm", "·" }
                                            span {
                                                class: "inline-flex items-center px-1.5 py-0.5 rounded bg-muted text-[11px] font-mono text-muted-foreground",
                                                title: "NIP-13 Proof of Work ({bits} leading zero bits)",
                                                "⛏ {bits}"
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                                {
                                    let edit_info = edit_cache::get_latest_edit_tracked(&event_id);
                                    if let Some(info) = edit_info {
                                        rsx! { EditStatus { edit_info: info, event_id: event_id.clone() } }
                                    } else {
                                        rsx! {}
                                    }
                                }
                                {
                                    if let Some(proxy_info) = nip48::get_proxy_info(&event) {
                                        rsx! {
                                            span { class: "text-muted-foreground text-sm", "·" }
                                            ProxyBadge { proxy_info }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                            }
                            NoteMenu {
                                author_pubkey: author_pubkey.clone(),
                                event_id: event_id.clone(),
                                event: (*event).clone(),
                            }
                        }
                        // Topic badge for kind 1111 posts with NIP-73 hashtag
                        {
                            if event.kind == Kind::Comment {
                                if let Some(topic_name) = crate::stores::topic_store::extract_topic_name(&event) {
                                    rsx! {
                                        div { class: "mb-1",
                                            crate::components::topic::TopicBadge { topic: topic_name }
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        {
                            let edit_info = edit_cache::get_latest_edit_tracked(&event_id);
                            let display_content = edit_info
                                .as_ref()
                                .map(|e| e.edited_content.clone())
                                .unwrap_or_else(|| content.clone());
                            let content_warning = nip36::get_content_warning(&event.tags);
                            rsx! {
                                div { class: "mb-3",
                                    SensitiveGuard {
                                        reason: content_warning,
                                        RichContent {
                                            content: display_content,
                                            tags: event.tags.iter().cloned().collect(),
                                            collapsible,
                                            interactive_media: true,
                                            author_pubkey: Some(author_pubkey.clone()),
                                            ancestor_event_ids: vec![event_id.clone()],
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let external_contents = nip73::extract_external_content(&event);
                            if !external_contents.is_empty() {
                                let contents_for_display: Vec<_> = external_contents
                                    .into_iter()
                                    .map(|(content, hint)| (content, hint.map(|u| u.to_string())))
                                    .collect();
                                rsx! {
                                    ExternalContentList { contents: contents_for_display, compact: true }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        {
                            let follow_reports =
                                crate::stores::social::wot_store::follow_reports_for_event(&event_id);
                            if !follow_reports.is_empty() {
                                let reason = follow_reports[0].report_type.clone();
                                let count = follow_reports.len();
                                rsx! {
                                    div {
                                        class: "mb-2 rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive flex items-center gap-1.5",
                                        span { "⚠" }
                                        span {
                                            if count == 1 {
                                                "Reported by 1 account you follow ({reason})"
                                            } else {
                                                "Reported by {count} accounts you follow ({reason})"
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        {
                            if let Some(target_sats) = nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()) {
                                let raised = *zap_amount_sats.read();
                                let pct = ((raised as f64 / target_sats.max(1) as f64) * 100.0).min(100.0);
                                rsx! {
                                    div {
                                        class: "mb-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 space-y-1",
                                        onclick: move |e: MouseEvent| e.stop_propagation(),
                                        div { class: "flex items-center justify-between text-xs",
                                            span { class: "font-medium text-amber-700 dark:text-amber-300", "⚡ ZapRaiser" }
                                            span { class: "font-mono text-foreground", "{raised} / {target_sats} sats ({pct:.0}%)" }
                                        }
                                        div { class: "w-full h-1.5 rounded-full bg-muted overflow-hidden",
                                            div {
                                                class: "h-full bg-amber-500 transition-all",
                                                style: "width: {pct:.1}%;",
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        NoteActionBar {
                            event: (*event).clone(),
                            event_id: event_id.clone(),
                            has_signer,
                            active_modal,
                            reply_count,
                            repost_count,
                            zap_amount_sats,
                            is_reposted,
                            user_repost_id,
                            is_zapped,
                            is_reposting,
                            is_bookmarking,
                            author_metadata,
                            reaction: reaction.clone(),
                        }
                    }
                }
            }
        }
        if *active_modal.read() == NoteModal::Reply {
            ReplyComposer {
                target: (*event).clone(),
                root_event: root_event.clone(),
                on_close: move |_| {
                    active_modal.set(NoteModal::None);
                },
                on_success: move |reply_event: NostrEvent| {
                    let current = *reply_count.read();
                    reply_count.set(current + 1);
                    if let Some(handler) = on_reply.as_ref() {
                        handler.call(reply_event);
                    }
                    active_modal.set(NoteModal::None);
                },
            }
        }
        if *active_modal.read() == NoteModal::Zap {
            ZapModal {
                recipient_pubkey: author_pubkey.clone(),
                recipient_name: display_name.clone(),
                lud16: author_metadata.read().as_ref().and_then(|m| m.lud16.clone()),
                lud06: author_metadata.read().as_ref().and_then(|m| m.lud06.clone()),
                event_id: Some(event_id.clone()),
                zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                zapraiser_raised_sats: *zap_amount_sats.read(),
                on_close: move |_| {
                    active_modal.set(NoteModal::None);
                },
            }
        }
        if *active_modal.read() == NoteModal::UndoRepostConfirm {
            ConfirmModal {
                title: "Delete Repost?".to_string(),
                message: "Are you sure you want to remove this repost?".to_string(),
                confirm_text: Some("Delete".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_cancel: move |_| active_modal.set(NoteModal::None),
                on_confirm: move |_| {
                    active_modal.set(NoteModal::None);
                    if let Some(repost_id) = user_repost_id.read().clone() {
                        is_reposting.set(true);
                        spawn(async move {
                            match delete_repost(repost_id).await {
                                Ok(()) => {
                                    log::info!("Repost deleted successfully");
                                    is_reposted.set(false);
                                    let current_count = *repost_count.peek();
                                    repost_count.set(current_count.saturating_sub(1));
                                    user_repost_id.set(None);
                                    is_reposting.set(false);
                                }
                                Err(e) => {
                                    log::error!("Failed to delete repost: {}", e);
                                    is_reposting.set(false);
                                }
                            }
                        });
                    } else {
                        log::warn!("Undo repost triggered but no repost ID available");
                    }
                },
            }
        }
    }
}
/// The card-local values [`NoteCountsSync`] copies a counts row into.
#[derive(Debug, Default, PartialEq)]
struct LocalCounts {
    replies: usize,
    reposts: usize,
    zap_amount_sats: u64,
    is_reposted: bool,
    user_repost_id: Option<String>,
    is_zapped: bool,
}

/// One equality-guarded write planned for the card's local signals.
#[derive(Debug, PartialEq)]
enum CountWrite {
    Reply(usize),
    Repost(usize),
    Zap(u64),
    Reposted(bool),
    RepostId(Option<String>),
    Zapped(bool),
}

/// Diff the fetched row — or the zero-fallback when neither the counts map
/// nor the global cache holds this event — against the card's current
/// values, and return only the writes that change something.
///
/// Every write is guarded because a signal write marks all subscribers dirty
/// even for an identical value, and this leaf runs for every mounted card on
/// every counts-map write: unguarded, each flush re-rendered the action row
/// of every card whose row had not moved.
///
/// The fallback keeps the optimistic repost state while it is live
/// (`user_repost_id` is the undo handle — that branch runs routinely during
/// scrolling and losing the handle breaks undo-repost, R2 review).
fn plan_count_writes(
    current: &LocalCounts,
    fetched: Option<&InteractionCounts>,
) -> Vec<CountWrite> {
    let mut writes = Vec::with_capacity(6);
    match fetched {
        Some(c) => {
            if current.replies != c.replies {
                writes.push(CountWrite::Reply(c.replies));
            }
            if current.reposts != c.reposts {
                writes.push(CountWrite::Repost(c.reposts));
            }
            if current.zap_amount_sats != c.zap_amount_sats {
                writes.push(CountWrite::Zap(c.zap_amount_sats));
            }
            let reposted = c.user_reposted.unwrap_or(false);
            if current.is_reposted != reposted {
                writes.push(CountWrite::Reposted(reposted));
            }
            if current.user_repost_id != c.user_repost_id {
                writes.push(CountWrite::RepostId(c.user_repost_id.clone()));
            }
            let zapped = c.user_zapped.unwrap_or(false);
            if current.is_zapped != zapped {
                writes.push(CountWrite::Zapped(zapped));
            }
        }
        None => {
            if current.replies != 0 {
                writes.push(CountWrite::Reply(0));
            }
            if current.zap_amount_sats != 0 {
                writes.push(CountWrite::Zap(0));
            }
            if current.is_zapped {
                writes.push(CountWrite::Zapped(false));
            }
            if current.user_repost_id.is_none() {
                if current.reposts != 0 {
                    writes.push(CountWrite::Repost(0));
                }
                if current.is_reposted {
                    writes.push(CountWrite::Reposted(false));
                }
            }
        }
    }
    writes
}

/// Invisible leaf owning count propagation for signal-fed cards (R3a).
///
/// Reads the feed's counts map *in its own scope* and copies this event's
/// row into the card's local action signals — so a count-batch write
/// re-runs only this tiny leaf (and the `NoteActionBar` leaf whose signals
/// it sets), never the whole `NoteCard` body.
///
/// While the map does not yet hold this event, falls back to the global
/// interaction cache (local-DB counts enqueued by `UseGlobalInteraction`)
/// so cards paint instant local counts before the batch lands — mirroring
/// the old card-scope fallback effect. Dynamic effect subscriptions mean
/// the global cache is only subscribed while the fallback path is taken.
///
/// Every signal write is equality-guarded via [`plan_count_writes`]: this
/// leaf re-runs for every card on every counts-map write, and an
/// unconditional `set` re-renders the action row even when the row is
/// unchanged.
#[component]
fn NoteCountsSync(
    event_id: String,
    counts: Signal<HashMap<String, InteractionCounts>>,
    reply_count: Signal<usize>,
    repost_count: Signal<usize>,
    zap_amount_sats: Signal<u64>,
    is_reposted: Signal<bool>,
    user_repost_id: Signal<Option<String>>,
    is_zapped: Signal<bool>,
    is_liked: Signal<bool>,
    like_count: Signal<usize>,
    user_reaction: Signal<Option<ReactionEmoji>>,
) -> Element {
    let mut reply_count = reply_count;
    let mut repost_count = repost_count;
    let mut zap_amount_sats = zap_amount_sats;
    let mut is_reposted = is_reposted;
    let mut user_repost_id = user_repost_id;
    let mut is_zapped = is_zapped;
    let mut is_liked = is_liked;
    let mut like_count = like_count;
    let mut user_reaction = user_reaction;
    use_effect(move || {
        let fetched = counts
            .read()
            .get(&event_id)
            .cloned()
            .or_else(|| get_global_interaction(&event_id));
        // Untracked peeks: the local signals are compared, not subscribed —
        // reading them here would widen the effect's dependency set.
        let current = LocalCounts {
            replies: *reply_count.peek(),
            reposts: *repost_count.peek(),
            zap_amount_sats: *zap_amount_sats.peek(),
            is_reposted: *is_reposted.peek(),
            user_repost_id: user_repost_id.peek().clone(),
            is_zapped: *is_zapped.peek(),
        };
        for write in plan_count_writes(&current, fetched.as_ref()) {
            match write {
                CountWrite::Reply(v) => reply_count.set(v),
                CountWrite::Repost(v) => repost_count.set(v),
                CountWrite::Zap(v) => zap_amount_sats.set(v),
                CountWrite::Reposted(v) => is_reposted.set(v),
                CountWrite::RepostId(v) => user_repost_id.set(v),
                CountWrite::Zapped(v) => is_zapped.set(v),
            }
        }
        if let Some(c) = &fetched {
            // Mirror `use_reaction`'s seed merge semantics: counts only
            // ever raise the optimistic like count; liked/reaction state
            // applies when the batch actually checked it.
            let current_likes = *like_count.peek();
            if c.likes > current_likes {
                like_count.set(c.likes);
            }
            if let Some(liked) = c.user_liked {
                if *is_liked.peek() != liked {
                    is_liked.set(liked);
                }
            }
            if let Some(emoji) = reaction_emoji_from_counts(c) {
                if user_reaction.peek().as_ref() != Some(&emoji) {
                    user_reaction.set(Some(emoji));
                }
            }
        }
    });
    rsx! {}
}

/// The reply/repost/like/zap/bookmark action row of a note card, extracted
/// so all count-derived *render* reads (button classes, counts, zap icon)
/// subscribe this leaf instead of the whole card body (R3a). Signal props
/// compare by handle identity, so this leaf re-renders only when a signal
/// it reads changes — count writes, modal toggles, optimistic updates —
/// and not when its parent re-renders.
#[component]
fn NoteActionBar(
    event: NostrEvent,
    event_id: String,
    has_signer: bool,
    active_modal: Signal<NoteModal>,
    reply_count: Signal<usize>,
    repost_count: Signal<usize>,
    zap_amount_sats: Signal<u64>,
    is_reposted: Signal<bool>,
    user_repost_id: Signal<Option<String>>,
    is_zapped: Signal<bool>,
    is_reposting: Signal<bool>,
    is_bookmarking: Signal<bool>,
    author_metadata: Signal<Option<nostr::nips::nip01::Metadata>>,
    reaction: UseReaction,
) -> Element {
    let mut active_modal = active_modal;
    let mut is_reposting = is_reposting;
    let mut is_reposted = is_reposted;
    let mut user_repost_id = user_repost_id;
    let mut repost_count = repost_count;
    let mut is_bookmarking = is_bookmarking;
    let repost_button_class = if *is_reposted.read() {
        "flex items-center text-green-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-green-500 transition"
    };
    let zap_button_class = if *is_zapped.read() {
        "flex items-center gap-1 text-yellow-500 transition px-2 py-1.5 rounded"
    } else {
        "flex items-center gap-1 text-muted-foreground hover:text-yellow-500 hover:bg-yellow-500/10 transition px-2 py-1.5 rounded"
    };
    // Reading the bookmarks store here (not in the card body) keeps every
    // card from re-rendering when any bookmark changes.
    let is_bookmarked = bookmarks::is_bookmarked(&event_id);
    let bookmark_button_class = if is_bookmarked {
        "flex items-center text-blue-500 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-blue-500 transition"
    };
    let nav = use_navigator();
    let event_id_repost = event_id.clone();
    let event_id_bookmark = event_id.clone();
    rsx! {
        div { class: "flex items-center justify-between max-w-md mt-2 -ml-2",
            button {
                class: "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 transition px-2 py-1.5 rounded",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    active_modal.set(NoteModal::Reply);
                },
                MessageCircleIcon {
                    class: "h-4 w-4".to_string(),
                    filled: false,
                }
                span { class: "text-xs",
                    {
                        let count = *reply_count.read();
                        if count > 500 {
                            "500+".to_string()
                        } else if count > 0 {
                            count.to_string()
                        } else {
                            "".to_string()
                        }
                    }
                }
            }
            div { class: "relative",
                button {
                    class: "{repost_button_class} hover:bg-green-500/10 gap-1 px-2 py-1.5 rounded",
                    disabled: !has_signer || *is_reposting.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        if has_signer && !*is_reposting.read() {
                        if *active_modal.read() == NoteModal::RepostMenu {
                            active_modal.set(NoteModal::None);
                        } else {
                            active_modal.set(NoteModal::RepostMenu);
                        }
                        }
                    },
                    Repeat2Icon {
                        class: "h-4 w-4".to_string(),
                        filled: false,
                    }
                    span { class: "text-xs",
                        {
                            let count = *repost_count.read();
                            if count > 500 {
                                "500+".to_string()
                            } else if count > 0 {
                                count.to_string()
                            } else {
                                "".to_string()
                            }
                        }
                    }
                }
                if *active_modal.read() == NoteModal::RepostMenu {
                    div {
                        class: "fixed inset-0 z-40",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            active_modal.set(NoteModal::None);
                        },
                    }
                    div {
                        class: "absolute bottom-full left-0 mb-1 bg-card border border-border rounded-lg shadow-lg py-1 min-w-[120px] z-50",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        button {
                            class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                if *is_reposted.read() {
                                    active_modal.set(NoteModal::UndoRepostConfirm);
                                } else {
                                    let event_id_clone = event_id_repost.clone();
                                    is_reposting.set(true);
                                    spawn(async move {
                                        match publish_repost(event_id_clone, None).await {
                                            Ok(repost_id) => {
                                                log::info!("Reposted event, repost ID: {}", repost_id);
                                                is_reposted.set(true);
                                                user_repost_id.set(Some(repost_id));
                                                let current_count = *repost_count.peek();
                                                repost_count.set(current_count + 1);
                                                is_reposting.set(false);
                                            }
                                            Err(e) => {
                                                log::error!("Failed to repost event: {}", e);
                                                is_reposting.set(false);
                                            }
                                        }
                                    });
                                }
                            },
                            Repeat2Icon {
                                class: "h-4 w-4".to_string(),
                                filled: false,
                            }
                            if *is_reposted.read() {
                                "Undo Repost"
                            } else {
                                "Repost"
                            }
                        }
                        button {
                            class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteModal::None);
                                let nevent = Nip19Event::new(event.id).author(event.pubkey);
                                match nevent.to_bech32() {
                                    Ok(nevent_str) => {
                                        nav.push(Route::NoteNew {
                                            quote: Some(nevent_str),
                                        });
                                    }
                                    Err(e) => {
                                        log::warn!("Failed to encode nevent for quote: {}", e);
                                    }
                                }
                            },
                            crate::components::icons::ChatDotsIcon { class: "h-4 w-4".to_string() }
                            "Quote"
                        }
                    }
                }
            }
            ReactionButton { reaction, has_signer }
            {
                let has_lightning = author_metadata
                    .read()
                    .as_ref()
                    .and_then(|m| m.lud16.as_ref().or(m.lud06.as_ref()))
                    .is_some();
                if has_lightning {
                    rsx! {
                        button {
                            class: "{zap_button_class}",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteModal::Zap);
                            },
                            ZapIcon { class: "h-4 w-4".to_string(), filled: *is_zapped.read() }
                            span { class: "text-xs",
                                {
                                    let amount = *zap_amount_sats.read();
                                    if amount > 0 { format_sats_compact(amount) } else { "".to_string() }
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
            button {
                class: "{bookmark_button_class} hover:bg-blue-500/10 px-2 py-1.5 rounded",
                disabled: !has_signer || *is_bookmarking.read(),
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    if !has_signer || *is_bookmarking.read() {
                        return;
                    }
                    let event_id_clone = event_id_bookmark.clone();
                    let currently_bookmarked = bookmarks::is_bookmarked(&event_id_clone);
                    is_bookmarking.set(true);
                    spawn(async move {
                        let result = if currently_bookmarked {
                            bookmarks::unbookmark_event(event_id_clone).await
                        } else {
                            bookmarks::bookmark_event(event_id_clone).await
                        };
                        match result {
                            Ok(_) => {
                                log::info!("Bookmark toggled successfully");
                            }
                            Err(e) => {
                                log::error!("Failed to toggle bookmark: {}", e);
                            }
                        }
                        is_bookmarking.set(false);
                    });
                },
                BookmarkIcon {
                    class: "h-4 w-4".to_string(),
                    filled: is_bookmarked,
                }
            }

        }
    }
}
/// Render protocol icon for NIP-48 proxy badges
fn ProtocolIcon(protocol: &Protocol) -> Element {
    match protocol {
        Protocol::ActivityPub => {
            rsx! {
                MastodonIcon { class: "w-3.5 h-3.5" }
            }
        }
        Protocol::ATProto => {
            rsx! {
                BlueskyIcon { class: "w-3.5 h-3.5" }
            }
        }
        Protocol::Rss => {
            rsx! {
                RssIcon { class: "w-3.5 h-3.5" }
            }
        }
        Protocol::Web => {
            rsx! {
                GlobeIcon { class: "w-3.5 h-3.5" }
            }
        }
        Protocol::Custom(_) => {
            rsx! {
                ExternalLinkIcon { class: "w-3.5 h-3.5" }
            }
        }
    }
}
/// NIP-48 Proxy Badge - shows origin for bridged content
/// Displays a small icon linking to the original source on another protocol
#[component]
fn ProxyBadge(proxy_info: nip48::ProxyInfo) -> Element {
    let display_name = proxy_info.display_name();
    let source_url = proxy_info.id.clone();
    if !is_valid_http_url(&source_url) {
        return rsx! {
            span {
                class: "inline-flex items-center text-muted-foreground",
                title: "Bridged from {display_name}",
                {ProtocolIcon(&proxy_info.protocol)}
            }
        };
    }
    rsx! {
        a {
            href: "{source_url}",
            target: "_blank",
            rel: "noopener noreferrer",
            class: "inline-flex items-center text-muted-foreground hover:text-foreground transition-colors",
            title: "View original on {display_name}",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            {ProtocolIcon(&proxy_info.protocol)}
        }
    }
}
#[component]
pub fn NoteCardSkeleton() -> Element {
    rsx! {
        div { class: "border-b border-gray-200 dark:border-gray-800 p-4 animate-pulse",
            div { class: "flex gap-3",
                div { class: "w-12 h-12 rounded-full bg-gray-300 dark:bg-gray-700" }
                div { class: "flex-1 space-y-2",
                    div { class: "h-4 bg-gray-300 dark:bg-gray-700 rounded w-1/4" }
                    div { class: "h-4 bg-gray-300 dark:bg-gray-700 rounded w-3/4" }
                    div { class: "h-4 bg-gray-300 dark:bg-gray-700 rounded w-1/2" }
                }
            }
        }
    }
}

#[cfg(test)]
mod count_sync_tests {
    use super::*;

    fn row(replies: usize, reposts: usize, zaps: u64) -> InteractionCounts {
        InteractionCounts {
            replies,
            reposts,
            zap_amount_sats: zaps,
            ..InteractionCounts::default()
        }
    }

    /// A row identical to the card's values plans no write at all — the
    /// case for every card whose row did not move when the counts map is
    /// extended for other ids.
    #[test]
    fn unchanged_row_plans_no_writes() {
        let c = row(3, 1, 21);
        let current = LocalCounts {
            replies: 3,
            reposts: 1,
            zap_amount_sats: 21,
            ..LocalCounts::default()
        };
        assert!(plan_count_writes(&current, Some(&c)).is_empty());
    }

    /// Only the fields that moved are written.
    #[test]
    fn changed_row_plans_only_the_changed_fields() {
        let mut c = row(3, 1, 21);
        c.user_reposted = Some(true);
        c.user_repost_id = Some("repost-id".to_string());
        c.user_zapped = Some(true);
        let current = LocalCounts {
            replies: 3,
            reposts: 1,
            zap_amount_sats: 21,
            ..LocalCounts::default()
        };
        assert_eq!(
            plan_count_writes(&current, Some(&c)),
            vec![
                CountWrite::Reposted(true),
                CountWrite::RepostId(Some("repost-id".to_string())),
                CountWrite::Zapped(true),
            ]
        );
    }

    /// An unchecked user flag (`None`) reads as `false` — a write only when
    /// the card currently holds `true`.
    #[test]
    fn unchecked_user_flags_read_as_false() {
        let c = row(0, 0, 0);
        let current = LocalCounts {
            is_reposted: true,
            is_zapped: true,
            user_repost_id: Some("stale".to_string()),
            ..LocalCounts::default()
        };
        assert_eq!(
            plan_count_writes(&current, Some(&c)),
            vec![
                CountWrite::Reposted(false),
                CountWrite::RepostId(None),
                CountWrite::Zapped(false),
            ]
        );
    }

    /// The zero-fallback is a no-op on an already-zero card.
    #[test]
    fn fallback_on_a_zero_card_plans_no_writes() {
        assert!(plan_count_writes(&LocalCounts::default(), None).is_empty());
    }

    /// The zero-fallback zeroes the counts but spares a live optimistic
    /// repost (the `user_repost_id` undo handle and its flags).
    #[test]
    fn fallback_spares_a_live_optimistic_repost() {
        let current = LocalCounts {
            replies: 2,
            reposts: 5,
            zap_amount_sats: 9,
            is_reposted: true,
            user_repost_id: Some("undo-handle".to_string()),
            is_zapped: true,
        };
        assert_eq!(
            plan_count_writes(&current, None),
            vec![
                CountWrite::Reply(0),
                CountWrite::Zap(0),
                CountWrite::Zapped(false),
            ]
        );
    }

    /// Without a live handle the fallback also resets the repost fields.
    #[test]
    fn fallback_resets_an_idle_repost_state() {
        let current = LocalCounts {
            reposts: 5,
            is_reposted: true,
            ..LocalCounts::default()
        };
        assert_eq!(
            plan_count_writes(&current, None),
            vec![CountWrite::Repost(0), CountWrite::Reposted(false)]
        );
    }
}
