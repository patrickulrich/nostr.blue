use crate::components::SensitiveGuard;
use crate::components::UserAvatar;
use crate::components::icons::{
    BchIcon, BlueskyIcon, BookmarkIcon, ExternalLinkIcon, GlobeIcon, LockIcon,
    MastodonIcon, MessageCircleIcon, Repeat2Icon, RssIcon, ScrupleIcon, ZapIcon,
};
use crate::components::{
    ConfirmModal, EditStatus, ExternalContentList, HiddenPostBanner, NoteMenu, ReactionButton,
    ReplyComposer, RichContent, ZapModal,
};
use crate::hooks::use_reaction::{reaction_emoji_from_counts, use_reaction_with_batch};
use crate::hooks::{ReactionEmoji, UseReaction};
use crate::hooks::use_global_interaction::{
    get_global_interaction, update_global_user_repost, UseGlobalInteraction,
};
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
use nostr::nips::nip10::{Marker as Nip10Marker, Nip10Tag};
use nostr::nips::nip48::Protocol;
use nostr_sdk::prelude::{Event as NostrEvent, EventId, Kind, PublicKey, Timestamp, ToBech32};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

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
    ZapBch,
    UndoRepostConfirm,
}

/// Resolved NIP-10/NIP-22 reply target for the compact 3-zone
/// `"Replying to @name"` header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplyTarget {
    pub parent_id: EventId,
    pub parent_author_hint: Option<PublicKey>,
    pub relay_hint: Option<String>,
}

/// Extract the direct parent event and best-known parent author from a reply
/// note's NIP-10 `e`/`p` tags (or NIP-22 lowercase `e` tag on comments).
///
/// Priority:
/// 1. Explicit NIP-10 `"reply"` marked `e` tag
/// 2. Explicit NIP-10 `"root"` marked `e` tag (direct reply to thread root)
/// 3. Legacy positional `e` tags (ignoring `"mention"`): last positional `e` tag
///
/// Parent author prefers the 5th element (`pubkey`) of the matched `e` tag,
/// falling back to the last `p` tag that differs from `event.pubkey` (or the
/// sole `p` tag for self-replies).
pub(crate) fn extract_reply_target(event: &NostrEvent) -> Option<ReplyTarget> {
    if !matches!(event.kind, Kind::TextNote | Kind::Comment) {
        return None;
    }

    // NIP-22 Kind::Comment uses lowercase `e` / `p` for direct parent and
    // uppercase `E` / `P` for root scope (never NIP-10 positional markers).
    if event.kind == Kind::Comment {
        let mut parent_e: Option<(EventId, Option<PublicKey>, Option<String>)> = None;
        let mut root_e: Option<(EventId, Option<PublicKey>, Option<String>)> = None;
        let mut parent_p: Option<PublicKey> = None;
        let mut root_p: Option<PublicKey> = None;
        for tag in event.tags.iter() {
            let s = tag.as_slice();
            let Some(k) = s.first().map(String::as_str) else {
                continue;
            };
            match k {
                "e" if parent_e.is_none() => {
                    if let Some(id) = s.get(1).and_then(|v| EventId::from_hex(v).ok()) {
                        let relay = s.get(2).filter(|r| !r.trim().is_empty()).cloned();
                        let pk = s.get(3).and_then(|v| PublicKey::from_hex(v).ok());
                        parent_e = Some((id, pk, relay));
                    }
                }
                "E" if root_e.is_none() => {
                    if let Some(id) = s.get(1).and_then(|v| EventId::from_hex(v).ok()) {
                        let relay = s.get(2).filter(|r| !r.trim().is_empty()).cloned();
                        let pk = s.get(3).and_then(|v| PublicKey::from_hex(v).ok());
                        root_e = Some((id, pk, relay));
                    }
                }
                "p" if parent_p.is_none() => {
                    parent_p = s.get(1).and_then(|v| PublicKey::from_hex(v).ok());
                }
                "P" if root_p.is_none() => {
                    root_p = s.get(1).and_then(|v| PublicKey::from_hex(v).ok());
                }
                _ => {}
            }
        }
        let (parent_id, tag_author, relay_hint) = parent_e.or(root_e)?;
        let parent_author_hint = tag_author.or(parent_p).or(root_p);
        return Some(ReplyTarget {
            parent_id,
            parent_author_hint,
            relay_hint,
        });
    }

    let mut marked_reply: Option<(EventId, Option<PublicKey>, Option<String>)> = None;
    let mut marked_root: Option<(EventId, Option<PublicKey>, Option<String>)> = None;
    let mut positional: Vec<(EventId, Option<PublicKey>, Option<String>)> = Vec::new();
    let mut has_explicit_marker = false;

    for tag in event.tags.iter() {
        if let Ok(Nip10Tag::Event {
            id,
            relay_hint,
            marker,
            public_key,
        }) = Nip10Tag::try_from(tag)
        {
            let relay_str = relay_hint.map(|u| u.to_string());
            match marker {
                Some(Nip10Marker::Reply) => {
                    has_explicit_marker = true;
                    marked_reply = Some((id, public_key, relay_str));
                }
                Some(Nip10Marker::Root) => {
                    has_explicit_marker = true;
                    if marked_root.is_none() {
                        marked_root = Some((id, public_key, relay_str));
                    }
                }
                None => {
                    let is_mention = tag
                        .as_slice()
                        .get(3)
                        .is_some_and(|m| m.eq_ignore_ascii_case("mention"));
                    if !is_mention {
                        positional.push((id, public_key, relay_str));
                    }
                }
            }
        }
    }

    let (parent_id, tag_author, relay_hint) = if let Some(hit) = marked_reply {
        hit
    } else if let Some(hit) = marked_root {
        hit
    } else if !has_explicit_marker {
        positional.pop()?
    } else {
        return None;
    };

    let parent_author_hint = tag_author.or_else(|| {
        let mut p_tags: Vec<PublicKey> = event
            .tags
            .iter()
            .filter(|t| t.kind() == "p")
            .filter_map(|t| t.content().and_then(|s| PublicKey::from_hex(s).ok()))
            .collect();
        if let Some(&non_self) = p_tags.iter().rev().find(|pk| **pk != event.pubkey) {
            Some(non_self)
        } else {
            p_tags.pop()
        }
    });

    Some(ReplyTarget {
        parent_id,
        parent_author_hint,
        relay_hint,
    })
}

fn opt_rc_ptr_eq<T>(a: &Option<Rc<T>>, b: &Option<Rc<T>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

#[derive(Props, Clone)]
pub struct NoteCardProps {
    #[props(into)]
    pub event: Arc<NostrEvent>,
    #[props(default = None)]
    pub repost_info: Option<(PublicKey, Timestamp)>,
    #[props(default = 0)]
    pub repost_others_count: usize,
    /// Batch-fetched interaction counts, passed as a prop (memoized). When
    /// supplied, the card copies counts into its local action signals via a
    /// card-scope effect.
    #[props(default = None)]
    pub precomputed_counts: Option<InteractionCounts>,
    /// True when the parent feed owns interaction batching & live streaming
    /// into `INTERACTION_REGISTRY` (e.g. `Home` viewport engagement + local DB
    /// counts). Suppresses `UseGlobalInteraction`'s duplicate micro-batch REQ
    /// while subscribing O(1) per-event to `INTERACTION_REGISTRY` in a leaf.
    #[props(default = false)]
    pub managed_counts: bool,
    #[props(default = true)]
    pub collapsible: bool,
    /// When `true` (reply-bearing feeds such as Following + Replies, Global,
    /// Relay feeds, Profile Replies, and custom feeds with replies enabled),
    /// renders the compact 3-zone `"Replying to @name"` context header above
    /// the post body.
    #[props(default = false)]
    pub show_reply_context: bool,
    /// When `true` (open feeds such as Global, Relay, and non-author Custom
    /// feeds), renders a compact O(1) WoT trust micro-cue next to non-followed
    /// trusted authors (2nd-hop or NIP-85).
    #[props(default = false)]
    pub show_wot_cue: bool,
    #[props(default = None)]
    pub cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)]
    pub cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)]
    pub cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default = None)]
    pub on_reply: Option<EventHandler<NostrEvent>>,
    #[props(default = None)]
    pub root_event: Option<NostrEvent>,
}

// Hand-written O(1) prop equality: Nostr events are content-addressed by
// `event.id` (so `Arc::ptr_eq || id == id` is exact for both Arc-sharing and
// `event.clone()` callers), and mute/block sets come from `use_mute_block_cache`
// immutable `Rc` snapshots (eliminating per-card deep `HashSet` comparisons on
// every windowed feed shift across Home, Profile, Explore, Trending, Hashtag,
// and Search).
impl PartialEq for NoteCardProps {
    fn eq(&self, other: &Self) -> bool {
        (Arc::ptr_eq(&self.event, &other.event) || self.event.id == other.event.id)
            && self.repost_info == other.repost_info
            && self.repost_others_count == other.repost_others_count
            && self.precomputed_counts == other.precomputed_counts
            && self.managed_counts == other.managed_counts
            && self.collapsible == other.collapsible
            && self.show_reply_context == other.show_reply_context
            && self.show_wot_cue == other.show_wot_cue
            && opt_rc_ptr_eq(&self.cached_muted_posts, &other.cached_muted_posts)
            && opt_rc_ptr_eq(&self.cached_blocked_users, &other.cached_blocked_users)
            && opt_rc_ptr_eq(&self.cached_muted_words, &other.cached_muted_words)
            && self.on_reply == other.on_reply
            && match (&self.root_event, &other.root_event) {
                (Some(a), Some(b)) => a.id == b.id,
                (None, None) => true,
                _ => false,
            }
    }
}

#[component]
pub fn NoteCard(props: NoteCardProps) -> Element {
    let NoteCardProps {
        event,
        repost_info,
        repost_others_count,
        precomputed_counts,
        managed_counts,
        collapsible,
        show_reply_context,
        show_wot_cue,
        cached_muted_posts,
        cached_blocked_users,
        cached_muted_words,
        on_reply,
        root_event,
    } = props;
    let author_pubkey = event.pubkey.to_string();
    let author_pubkey_like = author_pubkey.clone();
    let author_pubkey_for_fetch = author_pubkey.clone();
    let content = event.content.clone();
    let created_at = event.created_at;
    let event_id = event.id.to_string();
    let event_id_like = event_id.clone();
    let event_id_sync = event_id.clone();
    let is_reposting = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut user_repost_id = use_signal(|| None::<String>);
    let active_modal = use_signal(NoteModal::default);
    let mut is_zapped = use_signal(|| false);
    let is_bookmarking = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let mut scruple_tip_grains = use_signal(|| 0u64);
    let mut is_scruple_tipped = use_signal(|| false);
    let mut bch_tip_sats = use_signal(|| 0u64);
    let mut is_bch_tipped = use_signal(|| false);
    let reaction = use_reaction_with_batch(
        event_id_like.clone(),
        author_pubkey_like.clone(),
        precomputed_counts.as_ref(),
        precomputed_counts.is_some() || managed_counts,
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
    let event_for_extract = Arc::clone(&event);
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
    // * `precomputed_counts` prop (embedded/thread surfaces): card-scope
    //   effect below.
    // * Global `INTERACTION_REGISTRY` (Home + standalone cards): an O(1)
    //   per-key `NoteGlobalCountsSync` leaf below subscribes ONLY to this
    //   event's key so count updates never re-render the card body or any
    //   other card.
    let has_precomputed = precomputed_counts.is_some();
    // R4 review: ratchet only until the first counts row paints; accept
    // later rows verbatim. A permanent ratchet fights the viewer's
    // relay-truth replace (deletions / un-likes converge counts DOWNWARD
    // in the very maps that feed `precomputed_counts`), leaving the
    // visible badge stuck above the signal forever.
    let mut counts_painted = use_signal(|| false);
    use_effect(use_reactive(
        &precomputed_counts,
        move |counts_opt| {
            if let Some(counts) = counts_opt {
                if *counts_painted.peek() {
                    // Post-first-paint: track the incoming row verbatim —
                    // the source map's merge policy (relay-truth replace
                    // + max-merge elsewhere) already suppresses spurious
                    // dips, so any lowering reaching us here is intended.
                    reply_count.set(counts.replies);
                    repost_count.set(counts.reposts);
                    zap_amount_sats.set(counts.zap_amount_sats);
                    scruple_tip_grains.set(counts.scruple_tip_grains);
                    bch_tip_sats.set(counts.bch_tip_sats);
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
                    if counts.scruple_tip_grains > *scruple_tip_grains.peek() {
                        scruple_tip_grains.set(counts.scruple_tip_grains);
                    }
                    if counts.bch_tip_sats > *bch_tip_sats.peek() {
                        bch_tip_sats.set(counts.bch_tip_sats);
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
                if let Some(v) = counts.user_scruple_tipped {
                    is_scruple_tipped.set(v);
                }
                if let Some(v) = counts.user_bch_tipped {
                    is_bch_tipped.set(v);
                }
            }
        },
    ));
    let event_id_for_global = event_id.clone();
    let content_filter = crate::hooks::use_content_filter_with_reposter(
        event_id.clone(),
        author_pubkey.clone(),
        repost_info.map(|(pk, _)| pk.to_hex()),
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
    let reply_target = show_reply_context
        .then(|| extract_reply_target(event.as_ref()))
        .flatten();
    let nav = use_navigator();
    let event_route_nav = crate::utils::route_for_kind::route_for_event(&event);
    let is_hidden = content_filter.hidden();
    // Single edit lookup shared by both the header EditStatus badge and content display.
    let edit_info = edit_cache::get_latest_edit_tracked(&event_id);
    let zapraiser_target_sats =
        nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice());
    rsx! {
        if !managed_counts && !has_precomputed {
            UseGlobalInteraction { event_id: event_id_for_global }
        }
        if !has_precomputed {
            NoteGlobalCountsSync {
                event_id: event_id_sync.clone(),
                reply_count,
                repost_count,
                zap_amount_sats,
                scruple_tip_grains,
                bch_tip_sats,
                is_reposted,
                user_repost_id,
                is_zapped,
                is_scruple_tipped,
                is_bch_tipped,
                is_liked: reaction.is_liked,
                like_count: reaction.like_count,
                user_reaction: reaction.user_reaction,
            }
        }
        article {
            "data-event-id": "{event.id}",
            class: "border-b border-border p-4 hover:bg-accent/50 transition-colors cursor-pointer",
            onclick: move |_evt: MouseEvent| {
                if is_hidden {
                    return;
                }
                #[cfg(feature = "web")]
                {
                    if crate::platform::dom::target_matches(
                        _evt.data.as_web_event().as_ref(),
                        crate::platform::dom::INTERACTIVE_ELEMENT_SELECTOR,
                    ) {
                        return;
                    }
                    if crate::platform::dom::has_text_selection() {
                        return;
                    }
                    nav.push(event_route_nav.clone());
                }
                #[cfg(not(feature = "web"))]
                {
                    let coords = _evt.client_coordinates();
                    let route = event_route_nav.clone();
                    let selector_json = serde_json::to_string(
                        crate::platform::dom::INTERACTIVE_ELEMENT_SELECTOR,
                    )
                    .unwrap_or_else(|_| "\"a,button\"".to_string());
                    spawn(async move {
                        let script = format!(
                            r#"
                            return (function() {{
                                var sel = window.getSelection ? window.getSelection().toString() : '';
                                if (sel && sel.length > 0) return true;
                                var el = document.elementFromPoint({}, {});
                                return !!(el && el.closest && el.closest({}));
                            }})();
                            "#,
                            coords.x, coords.y, selector_json
                        );
                        let blocked = document::eval(&script)
                            .await
                            .ok()
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if !blocked {
                            nav.push(route);
                        }
                    });
                }
            },
            if is_hidden {
                if let Some(reason) = content_filter.hidden_reason() {
                    HiddenPostBanner {
                        reason,
                        on_show: move |_| content_filter.show_anyway(),
                    }
                }
            } else {
                if let Some((reposter_pubkey, repost_timestamp)) = repost_info {
                    NoteRepostBanner {
                        reposter_pubkey,
                        repost_timestamp,
                        repost_others_count,
                        reposter_metadata,
                    }
                }
                div { class: "flex gap-3",
                    NoteAuthorAvatarLink {
                        author_pubkey: author_pubkey.clone(),
                        author_metadata,
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "flex items-start justify-between gap-2 mb-1",
                            div { class: "flex items-center gap-2 flex-wrap",
                                NoteAuthorIdentityLine {
                                    author_pubkey: author_pubkey.clone(),
                                    timestamp: timestamp.clone(),
                                    author_metadata,
                                }
                                if show_wot_cue {
                                    crate::components::WotAuthorCue { author_pubkey: author_pubkey.clone() }
                                }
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
                                    if let Some(info) = edit_info.clone() {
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
                                crate::components::attestations::AttestationSummaryPill {
                                    assertion_ref: nostrblue_protocol::attestations::assertion_ref_for_event(event.as_ref()),
                                    assertion_kind: event.kind.as_u16(),
                                    fetch_on_mount: false,
                                    compact: true,
                                }
                            }
                            NoteMenu {
                                author_pubkey: author_pubkey.clone(),
                                event_id: event_id.clone(),
                                event: Arc::clone(&event),
                            }
                        }
                        if let Some(target) = reply_target {
                            ReplyContextLine { target }
                        }
                        // Topic badge for kind 1111 posts with NIP-73 hashtag
                        {
                            if event.kind == Kind::Comment {
                                if let Some(topic_name) = extract_topic_name_from_event(&event) {
                                    rsx! {
                                        div { class: "mb-1",
                                            crate::routes::social_spaces_split::TopicBadgeLazy { topic: topic_name }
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
                            let display_content = edit_info
                                .as_ref()
                                .map(|e| e.edited_content.clone())
                                .unwrap_or_else(|| content.clone());
                            let display_tags: Vec<nostr::event::Tag> = if let Some(ref ei) = edit_info {
                                let mut merged: Vec<nostr::event::Tag> =
                                    event.tags.iter().cloned().collect();
                                for tag in ei.edited_tags.iter() {
                                    if !merged.contains(tag) {
                                        merged.push(tag.clone());
                                    }
                                }
                                merged
                            } else {
                                event.tags.iter().cloned().collect()
                            };
                            let content_warning = nip36::get_content_warning(&event.tags);
                            let kind_num = event.kind.as_u16();
                            let specialized_card: Option<Element> = match kind_num {
                                31922 | 31923 => crate::utils::nip52::parse_calendar_event(&event)
                                    .ok()
                                    .map(|_| {
                                        rsx! {
                                            crate::routes::events_places_split::CalendarEventEmbedCardLazy {
                                                event: Box::new((*event).clone()),
                                                compact: false,
                                                show_rsvp_row: true,
                                                show_save: true,
                                            }
                                        }
                                    }),
                                31924 => crate::utils::nip52::parse_calendar(&event)
                                    .ok()
                                    .map(|_| {
                                        rsx! {
                                            crate::routes::events_places_split::CalendarCollectionCardLazy {
                                                event: Box::new((*event).clone()),
                                            }
                                        }
                                    }),
                                31925 => crate::utils::nip52::parse_calendar_rsvp(&event)
                                    .ok()
                                    .map(|_| {
                                        rsx! {
                                            crate::routes::events_places_split::CalendarRsvpCardLazy {
                                                event: Box::new((*event).clone()),
                                            }
                                        }
                                    }),
                                31926 => crate::utils::nip52::parse_availability_template(&event)
                                    .ok()
                                    .map(|_| {
                                        rsx! {
                                            crate::routes::events_places_split::AvailabilityEmbedCardLazy {
                                                event: Box::new((*event).clone()),
                                            }
                                        }
                                    }),
                                30311 => Some(rsx! {
                                    crate::routes::video_live_split::LiveStreamCardLazy {
                                        event: Box::new((*event).clone()),
                                    }
                                }),
                                1311 => Some(rsx! {
                                    crate::routes::video_live_split::LiveChatContextCardLazy {
                                        event: Box::new((*event).clone()),
                                    }
                                }),
                                1312 => Some(rsx! {
                                    crate::routes::video_live_split::LiveRaidCardLazy {
                                        event: Box::new((*event).clone()),
                                    }
                                }),
                                1313 => Some(rsx! {
                                    crate::routes::video_live_split::LiveClipCardLazy {
                                        event: Box::new((*event).clone()),
                                    }
                                }),
                                30312 => crate::utils::nip53::parse_meeting_space(&event)
                                    .ok()
                                    .map(|_| {
                                        rsx! {
                                            crate::routes::events_places_split::MeetingSpaceEmbedCardLazy {
                                                event: Box::new((*event).clone()),
                                            }
                                        }
                                    }),
                                30313 => crate::utils::nip53::parse_meeting_room_event(&event)
                                    .ok()
                                    .map(|_| {
                                        rsx! {
                                            crate::routes::events_places_split::MeetingRoomEmbedCardLazy {
                                                event: Box::new((*event).clone()),
                                            }
                                        }
                                    }),
                                34550 => event.tags.identifier().map(|_| {
                                    rsx! {
                                        crate::routes::social_spaces_split::CommunityEmbedEventLazy {
                                            event: Box::new((*event).clone()),
                                        }
                                    }
                                }),
                                4550 => nostrblue_protocol::nips::nip72::parse_approval(&event).map(
                                    |approval| {
                                        let comm_naddr = approval
                                            .community_a_tag
                                            .as_deref()
                                            .and_then(|a| {
                                                nostr::nips::nip01::Coordinate::parse(a)
                                                    .ok()
                                                    .and_then(|c| c.to_bech32().ok())
                                            });
                                        let comm_label = approval
                                            .community_a_tag
                                            .as_deref()
                                            .and_then(|a| a.splitn(3, ':').nth(2).map(str::to_string))
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| "Community".to_string());
                                        let preview_text = approval
                                            .embedded_event
                                            .as_ref()
                                            .map(|e| e.content.clone())
                                            .unwrap_or_default();
                                        rsx! {
                                            div {
                                                class: "rounded-xl border border-border bg-muted/30 p-3 space-y-1.5 text-sm",
                                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                                div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground",
                                                    span { class: "inline-flex items-center gap-1 font-medium text-emerald-600 dark:text-emerald-400",
                                                        crate::components::icons::CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Approved post in {comm_label}"
                                                    }
                                                    if let Some(ref addr) = comm_naddr {
                                                        Link {
                                                            to: Route::CommunityPage { naddr: addr.clone() },
                                                            class: "text-primary hover:underline font-medium",
                                                            "Open →"
                                                        }
                                                    }
                                                }
                                                if !preview_text.trim().is_empty() {
                                                    p { class: "text-foreground/90 line-clamp-4 whitespace-pre-wrap",
                                                        "{preview_text}"
                                                    }
                                                }
                                            }
                                        }
                                    },
                                ),
                                _ => None,
                            };
                            let community_badge_ref = if !matches!(event.kind.as_u16(), 34550 | 4550) {
                                nostrblue_protocol::nips::nip72::extract_community_coordinates(&event.tags)
                                    .into_iter()
                                    .next()
                                    .and_then(|a_tag| {
                                        let slug = a_tag.splitn(3, ':').nth(2)?.to_string();
                                        let label = format!("n/{slug}");
                                        let naddr = nostr::nips::nip01::Coordinate::parse(&a_tag)
                                            .ok()
                                            .and_then(|c| c.to_bech32().ok())?;
                                        Some((label, naddr))
                                    })
                            } else {
                                None
                            };
                            rsx! {
                                div { class: "mb-3",
                                    if let Some((comm_label, comm_naddr)) = community_badge_ref {
                                        div {
                                            class: "mb-1.5",
                                            onclick: move |e: MouseEvent| e.stop_propagation(),
                                            Link {
                                                to: Route::CommunityPage { naddr: comm_naddr },
                                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/10 hover:bg-primary/18 text-primary text-[11px] font-medium transition",
                                                crate::components::icons::UsersIcon { class: "w-3 h-3".to_string() }
                                                "{comm_label}"
                                            }
                                        }
                                    }
                                    SensitiveGuard {
                                        reason: content_warning,
                                        if let Some(card) = specialized_card {
                                            {card}
                                        } else {
                                            RichContent {
                                                content: display_content,
                                                tags: display_tags,
                                                collapsible,
                                                interactive_media: true,
                                                author_pubkey: Some(author_pubkey.clone()),
                                                ancestor_event_ids: vec![event_id.clone()],
                                            }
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
                        NoteFollowReportBanner { event_id: event_id.clone() }
                        if let Some(target_sats) = zapraiser_target_sats {
                            NoteZapRaiser {
                                target_sats,
                                zap_amount_sats,
                            }
                        }
                        NoteActionBar {
                            event: Arc::clone(&event),
                            event_id: event_id.clone(),
                            has_signer,
                            active_modal,
                            reply_count,
                            repost_count,
                            zap_amount_sats,
                            scruple_tip_grains,
                            bch_tip_sats,
                            is_reposted,
                            user_repost_id,
                            is_zapped,
                            is_scruple_tipped,
                            is_bch_tipped,
                            is_reposting,
                            is_bookmarking,
                            author_metadata,
                            reaction: reaction.clone(),
                        }
                    }
                }
            }
        }
        NoteModals {
            event: Arc::clone(&event),
            event_id: event_id.clone(),
            author_pubkey: author_pubkey.clone(),
            root_event,
            on_reply,
            active_modal,
            author_metadata,
            reply_count,
            repost_count,
            zap_amount_sats,
            is_reposted,
            user_repost_id,
            is_reposting,
        }
    }
}
/// The card-local values [`NoteCountsSync`] copies a counts row into.
#[derive(Debug, Default, PartialEq)]
struct LocalCounts {
    replies: usize,
    reposts: usize,
    zap_amount_sats: u64,
    scruple_tip_grains: u64,
    bch_tip_sats: u64,
    is_reposted: bool,
    user_repost_id: Option<String>,
    is_zapped: bool,
    is_scruple_tipped: bool,
    is_bch_tipped: bool,
}

/// One equality-guarded write planned for the card's local signals.
#[derive(Debug, PartialEq)]
enum CountWrite {
    Reply(usize),
    Repost(usize),
    Zap(u64),
    ScrupleTip(u64),
    BchTip(u64),
    Reposted(bool),
    RepostId(Option<String>),
    Zapped(bool),
    ScrupleTipped(bool),
    BchTipped(bool),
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
            if current.scruple_tip_grains != c.scruple_tip_grains {
                writes.push(CountWrite::ScrupleTip(c.scruple_tip_grains));
            }
            if current.bch_tip_sats != c.bch_tip_sats {
                writes.push(CountWrite::BchTip(c.bch_tip_sats));
            }
            // User-state flags (`user_reposted`, `user_repost_id`, `user_zapped`)
            // are only written when the incoming row explicitly checked them
            // (`Some(...)`). A `None` (unchecked batch/local count) must NOT
            // wipe optimistic repost/zap state or lose the undo-repost handle.
            if let Some(reposted) = c.user_reposted {
                if current.is_reposted != reposted {
                    writes.push(CountWrite::Reposted(reposted));
                }
                if !reposted && current.user_repost_id.is_some() && c.user_repost_id.is_none() {
                    writes.push(CountWrite::RepostId(None));
                }
            }
            if c.user_repost_id.is_some() && current.user_repost_id != c.user_repost_id {
                writes.push(CountWrite::RepostId(c.user_repost_id.clone()));
            }
            if let Some(zapped) = c.user_zapped
                && current.is_zapped != zapped
            {
                writes.push(CountWrite::Zapped(zapped));
            }
            if let Some(tipped) = c.user_scruple_tipped
                && current.is_scruple_tipped != tipped
            {
                writes.push(CountWrite::ScrupleTipped(tipped));
            }
            if let Some(tipped) = c.user_bch_tipped
                && current.is_bch_tipped != tipped
            {
                writes.push(CountWrite::BchTipped(tipped));
            }
        }
        None => {
            if current.replies != 0 {
                writes.push(CountWrite::Reply(0));
            }
            if current.zap_amount_sats != 0 {
                writes.push(CountWrite::Zap(0));
            }
            if current.scruple_tip_grains != 0 {
                writes.push(CountWrite::ScrupleTip(0));
            }
            if current.bch_tip_sats != 0 {
                writes.push(CountWrite::BchTip(0));
            }
            if current.is_zapped {
                writes.push(CountWrite::Zapped(false));
            }
            if current.is_scruple_tipped {
                writes.push(CountWrite::ScrupleTipped(false));
            }
            if current.is_bch_tipped {
                writes.push(CountWrite::BchTipped(false));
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

/// Invisible O(1) leaf owning count propagation from `INTERACTION_REGISTRY`.
///
/// Subscribes strictly to this event's key via `get_global_interaction` so
/// writes for any other event never trigger this leaf, the card body, or any
/// sibling card. Every signal write is equality-guarded via
/// [`plan_count_writes`].
#[component]
fn NoteGlobalCountsSync(
    event_id: String,
    reply_count: Signal<usize>,
    repost_count: Signal<usize>,
    zap_amount_sats: Signal<u64>,
    scruple_tip_grains: Signal<u64>,
    bch_tip_sats: Signal<u64>,
    is_reposted: Signal<bool>,
    user_repost_id: Signal<Option<String>>,
    is_zapped: Signal<bool>,
    is_scruple_tipped: Signal<bool>,
    is_bch_tipped: Signal<bool>,
    is_liked: Signal<bool>,
    like_count: Signal<usize>,
    user_reaction: Signal<Option<ReactionEmoji>>,
) -> Element {
    let mut reply_count = reply_count;
    let mut repost_count = repost_count;
    let mut zap_amount_sats = zap_amount_sats;
    let mut scruple_tip_grains = scruple_tip_grains;
    let mut bch_tip_sats = bch_tip_sats;
    let mut is_reposted = is_reposted;
    let mut user_repost_id = user_repost_id;
    let mut is_zapped = is_zapped;
    let mut is_scruple_tipped = is_scruple_tipped;
    let mut is_bch_tipped = is_bch_tipped;
    let mut is_liked = is_liked;
    let mut like_count = like_count;
    let mut user_reaction = user_reaction;
    use_effect(use_reactive(&event_id, move |eid| {
        let fetched = get_global_interaction(&eid);
        // Untracked peeks: the local signals are compared, not subscribed —
        // reading them here would widen the effect's dependency set.
        let current = LocalCounts {
            replies: *reply_count.peek(),
            reposts: *repost_count.peek(),
            zap_amount_sats: *zap_amount_sats.peek(),
            scruple_tip_grains: *scruple_tip_grains.peek(),
            bch_tip_sats: *bch_tip_sats.peek(),
            is_reposted: *is_reposted.peek(),
            user_repost_id: user_repost_id.peek().clone(),
            is_zapped: *is_zapped.peek(),
            is_scruple_tipped: *is_scruple_tipped.peek(),
            is_bch_tipped: *is_bch_tipped.peek(),
        };
        for write in plan_count_writes(&current, fetched.as_ref()) {
            match write {
                CountWrite::Reply(v) => reply_count.set(v),
                CountWrite::Repost(v) => repost_count.set(v),
                CountWrite::Zap(v) => zap_amount_sats.set(v),
                CountWrite::ScrupleTip(v) => scruple_tip_grains.set(v),
                CountWrite::BchTip(v) => bch_tip_sats.set(v),
                CountWrite::Reposted(v) => is_reposted.set(v),
                CountWrite::RepostId(v) => user_repost_id.set(v),
                CountWrite::Zapped(v) => is_zapped.set(v),
                CountWrite::ScrupleTipped(v) => is_scruple_tipped.set(v),
                CountWrite::BchTipped(v) => is_bch_tipped.set(v),
            }
        }
        if let Some(c) = &fetched {
            let current_likes = *like_count.peek();
            if c.likes != current_likes && (c.likes > current_likes || c.user_liked == Some(false)) {
                like_count.set(c.likes);
            }
            if let Some(liked) = c.user_liked {
                let current_liked = *is_liked.peek();
                if current_liked != liked {
                    is_liked.set(liked);
                }
            }
            if c.user_liked == Some(false) {
                if user_reaction.peek().is_some() {
                    user_reaction.set(None);
                }
            } else if let Some(emoji) = reaction_emoji_from_counts(c) {
                let differs = user_reaction.peek().as_ref() != Some(&emoji);
                if differs {
                    user_reaction.set(Some(emoji));
                }
            }
        }
    }));
    rsx! {}
}

/// Isolated repost header leaf: subscribing to `reposter_metadata` here
/// avoids re-rendering `NoteCard` / `RichContent` when the reposter's kind-0
/// metadata arrives asynchronously.
#[component]
pub(crate) fn NoteRepostBanner(
    reposter_pubkey: PublicKey,
    repost_timestamp: Timestamp,
    repost_others_count: usize,
    reposter_metadata: Signal<Option<nostr::nips::nip01::Metadata>>,
) -> Element {
    let reposter_pubkey_str = reposter_pubkey.to_string();
    let reposter_display = reposter_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&reposter_pubkey_str));
    let repost_time = format_relative_time_or(repost_timestamp.as_secs(), "just now");
    rsx! {
        div { class: "flex items-center gap-2 text-sm text-muted-foreground mb-2",
            Repeat2Icon { class: "w-4 h-4" }
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&reposter_pubkey_str),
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
}

/// Self-contained repost attribution row for non-`NoteCard` feed cards
/// (`PhotoCard`, `VideoCard`, `ArticleCard`, `PollCard`, `VoiceMessageCard`,
/// `HighlightCard`) so Kind-16 generic reposts render with identical attribution.
#[component]
pub fn RepostAttributionRow(
    reposter_pubkey: PublicKey,
    repost_timestamp: Timestamp,
    #[props(default = 0)] repost_others_count: usize,
) -> Element {
    let pk_hex = reposter_pubkey.to_hex();
    let reposter_metadata = crate::hooks::use_author_metadata(pk_hex);
    rsx! {
        div { class: "px-4 pt-3 -mb-1",
            NoteRepostBanner {
                reposter_pubkey,
                repost_timestamp,
                repost_others_count,
                reposter_metadata,
            }
        }
    }
}

pub use nostrblue_shared_ui::components::note_follow_report_banner::NoteFollowReportBanner;

/// Isolated ZapRaiser progress leaf so live zap-amount ticks never re-render `RichContent`.
#[component]
fn NoteZapRaiser(target_sats: u64, zap_amount_sats: Signal<u64>) -> Element {
    let raised = *zap_amount_sats.read();
    let pct = ((raised as f64 / target_sats.max(1) as f64) * 100.0).min(100.0);
    rsx! {
        div {
            class: "mb-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 space-y-1",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { class: "flex items-center justify-between text-xs",
                span { class: "inline-flex items-center gap-1 font-medium text-amber-700 dark:text-amber-300",
                    ZapIcon { class: "w-3.5 h-3.5".to_string(), filled: true }
                    "ZapRaiser"
                }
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
}

/// Isolated modal host leaf so toggling Reply/Zap/UndoRepost dialogs or reading
/// `author_metadata` / `zap_amount_sats` never re-renders the note body.
#[component]
#[allow(clippy::too_many_arguments)]
fn NoteModals(
    event: Arc<NostrEvent>,
    event_id: String,
    author_pubkey: String,
    root_event: Option<NostrEvent>,
    on_reply: Option<EventHandler<NostrEvent>>,
    mut active_modal: Signal<NoteModal>,
    author_metadata: Signal<Option<nostr::nips::nip01::Metadata>>,
    mut reply_count: Signal<usize>,
    mut repost_count: Signal<usize>,
    zap_amount_sats: Signal<u64>,
    mut is_reposted: Signal<bool>,
    mut user_repost_id: Signal<Option<String>>,
    mut is_reposting: Signal<bool>,
) -> Element {
    match *active_modal.read() {
        NoteModal::None => rsx! {},
        NoteModal::Reply => rsx! {
            ReplyComposer {
                target: (*event).clone(),
                root_event: root_event.clone(),
                on_close: move |_| {
                    active_modal.set(NoteModal::None);
                },
                on_success: move |reply_event: NostrEvent| {
                    let current = *reply_count.peek();
                    reply_count.set(current + 1);
                    if let Some(handler) = on_reply.as_ref() {
                        handler.call(reply_event);
                    }
                    active_modal.set(NoteModal::None);
                },
            }
        },
        NoteModal::Zap | NoteModal::ZapBch => {
            let open_bch = *active_modal.read() == NoteModal::ZapBch;
            let meta = author_metadata.read();
            let zap_display_name = meta
                .as_ref()
                .and_then(crate::stores::profiles::display_name_or_name)
                .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
            let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
            let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
            drop(meta);
            rsx! {
                ZapModal {
                    recipient_pubkey: author_pubkey.clone(),
                    recipient_name: zap_display_name,
                    lud16,
                    lud06,
                    event_id: Some(event_id.clone()),
                    target_kind: Some(event.kind.as_u16()),
                    initial_asset: open_bch.then_some(crate::services::payments::asset::PaymentAsset::BchSats),
                    zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                    zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                    zapraiser_raised_sats: *zap_amount_sats.read(),
                    on_close: move |_| {
                        active_modal.set(NoteModal::None);
                    },
                }
            }
        }
        NoteModal::UndoRepostConfirm => {
            let event_id_for_undo = event_id.clone();
            rsx! {
                ConfirmModal {
                    title: "Delete Repost?".to_string(),
                    message: "Are you sure you want to remove this repost?".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    on_cancel: move |_| active_modal.set(NoteModal::None),
                    on_confirm: move |_| {
                        active_modal.set(NoteModal::None);
                        if let Some(repost_id) = user_repost_id.peek().clone() {
                            let target_eid = event_id_for_undo.clone();
                            is_reposting.set(true);
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "note_delete_repost",
                                async move {
                                    match delete_repost(repost_id).await {
                                        Ok(()) => {
                                            log::info!("Repost deleted successfully");
                                            let next_count = repost_count
                                                .try_write()
                                                .map(|mut s| {
                                                    *s = s.saturating_sub(1);
                                                    *s
                                                })
                                                .unwrap_or(0);
                                            if let Ok(mut s) = is_reposted.try_write() {
                                                *s = false;
                                            }
                                            if let Ok(mut s) = user_repost_id.try_write() {
                                                *s = None;
                                            }
                                            update_global_user_repost(&target_eid, false, next_count, None);
                                            if let Ok(mut s) = is_reposting.try_write() {
                                                *s = false;
                                            }
                                        }
                                        Err(e) => {
                                            log::error!("Failed to delete repost: {}", e);
                                            if let Ok(mut s) = is_reposting.try_write() {
                                                *s = false;
                                            }
                                        }
                                    }
                                },
                            );
                        } else {
                            log::warn!("Undo repost triggered but no repost ID available");
                        }
                    },
                }
            }
        }
    }
}

/// Isolated avatar leaf so async `author_metadata` arrival updates only the
/// avatar without re-rendering the note body.
#[component]
fn NoteAuthorAvatarLink(
    author_pubkey: String,
    author_metadata: Signal<Option<nostr::nips::nip01::Metadata>>,
) -> Element {
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    rsx! {
        div { class: "shrink-0",
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                },
                onclick: move |e: MouseEvent| e.stop_propagation(),
                UserAvatar {
                    picture: profile_picture,
                    name: display_name,
                    class: "w-12 h-12 rounded-full".to_string(),
                    disc_class: "bg-gradient-to-br from-blue-400 to-purple-500 text-white font-bold text-lg".to_string(),
                    alt: "Profile picture".to_string(),
                    author_pubkey: Some(author_pubkey),
                }
            }
        }
    }
}

/// Isolated display-name / handle / timestamp leaf so async `author_metadata`
/// updates never re-render `RichContent`.
#[component]
fn NoteAuthorIdentityLine(
    author_pubkey: String,
    timestamp: String,
    author_metadata: Signal<Option<nostr::nips::nip01::Metadata>>,
) -> Element {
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
                    Err(_) => truncate_pubkey(&author_pubkey),
                }
            } else {
                "unknown".to_string()
            }
        });
    rsx! {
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
    }
}

/// Compact 3-zone `"Replying to @name"` header for reply-bearing feeds:
/// - `"Replying to"` links directly to the parent thread event (`stop_propagation`).
/// - `"@name"` links directly to the parent author's `npub` profile (`stop_propagation`).
/// - Clicking anywhere else on the card navigates directly to the shown reply itself.
#[component]
fn ReplyContextLine(target: ReplyTarget) -> Element {
    let parent_id = target.parent_id;
    let cached_parent = crate::stores::event_cache::get_note(&parent_id);
    let mut acquired: Signal<Option<EventId>> = use_signal(|| None);

    // If the parent author wasn't carried in tags and the parent note isn't
    // already cached, acquire it via the shared `EVENT_REF_FINDER` coalescer.
    let need_parent_lookup = target.parent_author_hint.is_none() && cached_parent.is_none();
    let relay_hint = target.relay_hint.clone();
    use_effect(use_reactive!(|parent_id, need_parent_lookup| {
        if !need_parent_lookup {
            return;
        }
        if *acquired.peek() != Some(parent_id) {
            if let Some(old) = acquired.peek().as_ref().copied() {
                crate::stores::subscription_coordinator::release_event_ref(&old);
            }
            let relays: Vec<String> = relay_hint.iter().cloned().collect();
            crate::stores::subscription_coordinator::acquire_event_ref_with_hints(
                parent_id,
                None,
                relays,
            );
            acquired.set(Some(parent_id));
        }
    }));
    use_drop(move || {
        if let Some(id) = acquired.try_write().ok().and_then(|mut w| w.take()) {
            crate::stores::subscription_coordinator::release_event_ref(&id);
        }
    });

    // Prefer the exact parent event's pubkey when cached; fall back to the
    // NIP-10 e-tag / p-tag author hint.
    let resolved_author_hex = cached_parent
        .as_ref()
        .map(|entity| entity.event.pubkey.to_hex())
        .or_else(|| target.parent_author_hint.map(|pk| pk.to_hex()));

    let parent_author_meta =
        crate::hooks::use_author_metadata(resolved_author_hex.clone().unwrap_or_default());
    let parent_display_name = resolved_author_hex.as_ref().map(|pk_hex| {
        parent_author_meta
            .read()
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name)
            .unwrap_or_else(|| truncate_pubkey(pk_hex))
    });
    let parent_id_hex = parent_id.to_hex();
    let parent_route = Route::AddressViewer {
        address: crate::utils::nips::nip19_urls::note_route_id(
            &parent_id_hex,
            resolved_author_hex.as_deref(),
        ),
    };

    rsx! {
        div { class: "flex items-center gap-1 text-xs text-muted-foreground mb-1 flex-wrap",
            Link {
                to: parent_route,
                onclick: move |e: MouseEvent| e.stop_propagation(),
                class: "hover:underline hover:text-foreground transition-colors",
                "Replying to"
            }
            if let (Some(pk_hex), Some(name)) = (&resolved_author_hex, &parent_display_name) {
                Link {
                    to: Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(pk_hex),
                    },
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    class: "text-primary hover:underline font-medium",
                    "@{name}"
                }
            }
        }
    }
}

/// The reply/repost/like/zap/bookmark action row of a note card, extracted
/// so all count-derived *render* reads (button classes, counts, zap icon)
/// subscribe this leaf instead of the whole card body (R3a). Signal props
/// compare by handle identity, so this leaf re-renders only when a signal
/// it reads changes — count writes, modal toggles, optimistic updates —
/// and not when its parent re-renders.
#[component]
fn NoteActionBar(
    event: Arc<NostrEvent>,
    event_id: String,
    has_signer: bool,
    active_modal: Signal<NoteModal>,
    reply_count: Signal<usize>,
    repost_count: Signal<usize>,
    zap_amount_sats: Signal<u64>,
    scruple_tip_grains: Signal<u64>,
    bch_tip_sats: Signal<u64>,
    is_reposted: Signal<bool>,
    user_repost_id: Signal<Option<String>>,
    is_zapped: Signal<bool>,
    is_scruple_tipped: Signal<bool>,
    is_bch_tipped: Signal<bool>,
    is_reposting: Signal<bool>,
    is_bookmarking: Signal<bool>,
    author_metadata: Signal<Option<nostr::nips::nip01::Metadata>>,
    reaction: UseReaction,
) -> Element {
    let mut active_modal = active_modal;
    let mut show_repost_menu = use_signal(|| false);
    let mut is_reposting = is_reposting;
    let mut is_reposted = is_reposted;
    let mut user_repost_id = user_repost_id;
    let mut repost_count = repost_count;
    let mut is_bookmarking = is_bookmarking;
    let is_protected = event.is_protected();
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
    #[cfg(feature = "bch")]
    let bch_author_pk_hex = event.pubkey.to_hex();
    rsx! {
        div { class: "flex items-center justify-between max-w-md mt-2 -ml-2",
            button {
                r#type: "button",
                aria_label: "Reply",
                title: if has_signer { "Reply" } else { "Sign in to reply" },
                disabled: !has_signer,
                class: "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 transition px-2 py-1.5 rounded disabled:opacity-50",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    if has_signer {
                        active_modal.set(NoteModal::Reply);
                    }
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
                    r#type: "button",
                    aria_label: if *is_reposted.read() { "Reposted — open repost options" } else { "Repost or quote" },
                    title: if *is_reposted.read() { "Reposted" } else { "Repost or quote" },
                    class: "{repost_button_class} hover:bg-green-500/10 gap-1 px-2 py-1.5 rounded disabled:opacity-50",
                    disabled: !has_signer || *is_reposting.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        if has_signer && !*is_reposting.read() {
                            let next = !*show_repost_menu.peek();
                            show_repost_menu.set(next);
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
                if *show_repost_menu.read() {
                    crate::components::ActionMenuPanel {
                        label: "Repost options".to_string(),
                        is_open: show_repost_menu,
                        class: Some("absolute bottom-full left-0 mb-1 bg-card border border-border rounded-lg shadow-lg py-1 min-w-[120px] z-50".to_string()),
                        button {
                            class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed",
                            disabled: is_protected && !*is_reposted.read(),
                            title: if is_protected && !*is_reposted.read() {
                                "Protected post (NIP-70) cannot be reposted"
                            } else {
                                ""
                            },
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_repost_menu.set(false);
                                if *is_reposted.read() {
                                    active_modal.set(NoteModal::UndoRepostConfirm);
                                } else if !is_protected {
                                    let event_id_clone = event_id_repost.clone();
                                    is_reposting.set(true);
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "note_publish_repost",
                                        async move {
                                            match publish_repost(event_id_clone.clone(), None).await {
                                                Ok(repost_id) => {
                                                    log::info!("Reposted event, repost ID: {}", repost_id);
                                                    if let Ok(mut s) = is_reposted.try_write() {
                                                        *s = true;
                                                    }
                                                    if let Ok(mut s) = user_repost_id.try_write() {
                                                        *s = Some(repost_id.clone());
                                                    }
                                                    let next_count = repost_count
                                                        .try_write()
                                                        .map(|mut s| {
                                                            *s = s.saturating_add(1);
                                                            *s
                                                        })
                                                        .unwrap_or(1);
                                                    update_global_user_repost(
                                                        &event_id_clone,
                                                        true,
                                                        next_count,
                                                        Some(repost_id),
                                                    );
                                                    if let Ok(mut s) = is_reposting.try_write() {
                                                        *s = false;
                                                    }
                                                }
                                                Err(e) => {
                                                    log::error!("Failed to repost event: {}", e);
                                                    if let Ok(mut s) = is_reposting.try_write() {
                                                        *s = false;
                                                    }
                                                }
                                            }
                                        },
                                    );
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
                            r#type: "button",
                            class: "w-full px-3 py-2 text-left hover:bg-accent text-sm flex items-center gap-2",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_repost_menu.set(false);
                                let nevent_str = crate::utils::nips::nip19_urls::note_route_id_with_kind(
                                    &event.id.to_hex(),
                                    Some(&event.pubkey.to_hex()),
                                    Some(event.kind),
                                );
                                nav.push(Route::NoteNew {
                                    quote: Some(nevent_str),
                                });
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
                    #[cfg(feature = "bch")]
                    let pk_prefetch = bch_author_pk_hex.clone();
                    rsx! {
                        button {
                            r#type: "button",
                            aria_label: "Zap note",
                            title: "Zap",
                            class: "{zap_button_class}",
                            onmouseenter: move |_| {
                                #[cfg(feature = "bch")]
                                {
                                    if crate::stores::bch::verifier::is_bch_verification_enabled()
                                        && crate::stores::bch::peek_recipient_info(&pk_prefetch).is_none()
                                    {
                                        crate::stores::bch::queue_bch_address_request(pk_prefetch.clone());
                                    }
                                }
                            },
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
            {
                #[cfg(feature = "scruple")]
                let scruple_grains = *scruple_tip_grains.read();
                #[cfg(not(feature = "scruple"))]
                let scruple_grains = 0u64;
                if scruple_grains > 0 {
                    let scruple_cls = if *is_scruple_tipped.read() {
                        "flex items-center gap-1 text-teal-600 dark:text-teal-400 transition px-2 py-1.5 rounded"
                    } else {
                        "flex items-center gap-1 text-teal-600/85 dark:text-teal-400/85 hover:text-teal-500 hover:bg-teal-500/10 transition px-2 py-1.5 rounded"
                    };
                    rsx! {
                        button {
                            r#type: "button",
                            aria_label: "Scruple tips on this note",
                            title: "Scruple Tips",
                            class: "{scruple_cls}",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteModal::Zap);
                            },
                            ScrupleIcon { class: "h-4 w-4".to_string() }
                            span { class: "text-xs font-mono",
                                "{nostrblue_protocol::scruple_tips::format_scruple_auto(scruple_grains)}"
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
            {
                #[cfg(feature = "bch")]
                let (bch_sats, show_bch_btn, bch_author_pk) = {
                    let sats = *bch_tip_sats.read();
                    let author_pk = bch_author_pk_hex.clone();
                    let bch_enabled =
                        crate::stores::bch::verifier::is_bch_verification_enabled_tracked();
                    let author_has_bch = bch_enabled
                        && (crate::stores::bch::get_recipient_info_tracked(&author_pk).is_some()
                            || author_metadata
                                .read()
                                .as_ref()
                                .and_then(|m| m.custom.get("bch_address"))
                                .and_then(|v| v.as_str())
                                .is_some_and(|s| !s.trim().is_empty()));
                    (sats, sats > 0 || author_has_bch, author_pk)
                };
                #[cfg(not(feature = "bch"))]
                let (bch_sats, show_bch_btn) = (0u64, false);
                if show_bch_btn {
                    let bch_cls = if *is_bch_tipped.read() {
                        "flex items-center gap-1 text-emerald-600 dark:text-emerald-400 transition px-2 py-1.5 rounded"
                    } else if bch_sats > 0 {
                        "flex items-center gap-1 text-emerald-600/85 dark:text-emerald-400/85 hover:text-emerald-500 hover:bg-emerald-500/10 transition px-2 py-1.5 rounded"
                    } else {
                        "flex items-center gap-1 text-muted-foreground hover:text-emerald-500 hover:bg-emerald-500/10 transition px-2 py-1.5 rounded"
                    };
                    rsx! {
                        button {
                            r#type: "button",
                            aria_label: if bch_sats > 0 { "Bitcoin Cash tips on this note" } else { "Tip with Bitcoin Cash" },
                            title: if bch_sats > 0 { "Bitcoin Cash Tips" } else { "Tip BCH" },
                            class: "{bch_cls}",
                            onmouseenter: move |_| {
                                #[cfg(feature = "bch")]
                                {
                                    if crate::stores::bch::peek_recipient_info(&bch_author_pk).is_none() {
                                        crate::stores::bch::queue_bch_address_request(bch_author_pk.clone());
                                    }
                                }
                            },
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                active_modal.set(NoteModal::ZapBch);
                            },
                            BchIcon { class: "h-4 w-4".to_string() }
                            if bch_sats > 0 {
                                span { class: "text-xs font-mono",
                                    "{nostrblue_protocol::bch_tips::format_bch_auto(bch_sats)}"
                                }
                            }
                        }
                    }
                } else {
                    rsx! {}
                }
            }
            button {
                r#type: "button",
                aria_label: if is_bookmarked { "Remove bookmark" } else { "Bookmark note" },
                title: if is_bookmarked { "Bookmarked" } else { "Bookmark" },
                class: "{bookmark_button_class} hover:bg-blue-500/10 px-2 py-1.5 rounded disabled:opacity-50",
                disabled: !has_signer || *is_bookmarking.read(),
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    if !has_signer || *is_bookmarking.read() {
                        return;
                    }
                    let event_id_clone = event_id_bookmark.clone();
                    let currently_bookmarked = bookmarks::is_bookmarked(&event_id_clone);
                    is_bookmarking.set(true);
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "note_toggle_bookmark",
                        async move {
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
                            if let Ok(mut s) = is_bookmarking.try_write() {
                                *s = false;
                            }
                        },
                    );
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
        div { class: "border-b border-border p-4 animate-pulse",
            div { class: "flex gap-3",
                div { class: "w-12 h-12 rounded-full bg-muted shrink-0" }
                div { class: "flex-1 space-y-2.5",
                    div { class: "h-3.5 bg-muted rounded w-1/3" }
                    div { class: "h-3.5 bg-muted rounded w-5/6" }
                    div { class: "h-3.5 bg-muted rounded w-2/3" }
                }
            }
        }
    }
}

/// Lightweight protocol-only NIP-73/NIP-22 topic extractor so `NoteCard` never
/// statically imports `nostrblue_social_spaces::stores::topic_store`.
fn extract_topic_name_from_event(event: &nostr_sdk::prelude::Event) -> Option<String> {
    use nostr_sdk::prelude::{ExternalContentId, Nip22Tag};
    const LEGACY_TOPIC_URL_BASE: &str = "https://nostr.blue/topics/t/";
    let url_to_topic = |url: &str| -> Option<String> {
        url.strip_prefix(LEGACY_TOPIC_URL_BASE)
            .map(|s| s.trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
    };
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Hashtag(name),
            uppercase: true,
            ..
        }) = Nip22Tag::try_from(tag)
        {
            return Some(name.clone());
        }
    }
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Hashtag(name),
            ..
        }) = Nip22Tag::try_from(tag)
        {
            return Some(name.clone());
        }
    }
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Url(url),
            uppercase: true,
            ..
        }) = Nip22Tag::try_from(tag)
            && let Some(name) = url_to_topic(url.as_str())
        {
            return Some(name);
        }
    }
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Url(url),
            ..
        }) = Nip22Tag::try_from(tag)
            && let Some(name) = url_to_topic(url.as_str())
        {
            return Some(name);
        }
    }
    None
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

    /// An unchecked user flag (`None`) must NOT wipe live optimistic repost/zap
    /// state or drop the `user_repost_id` undo handle (S1 regression guard).
    #[test]
    fn unchecked_user_flags_preserve_optimistic_state() {
        let c = row(1, 2, 21);
        let current = LocalCounts {
            replies: 1,
            reposts: 2,
            zap_amount_sats: 21,
            is_reposted: true,
            is_zapped: true,
            user_repost_id: Some("undo-handle".to_string()),
            ..LocalCounts::default()
        };
        assert!(plan_count_writes(&current, Some(&c)).is_empty());

        // Explicit `Some(false)` DOES clear optimistic state (e.g. synced un-repost).
        let mut cleared = row(1, 1, 21);
        cleared.user_reposted = Some(false);
        cleared.user_zapped = Some(false);
        assert_eq!(
            plan_count_writes(&current, Some(&cleared)),
            vec![
                CountWrite::Repost(1),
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
            ..LocalCounts::default()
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

    #[test]
    fn extract_reply_target_prefers_marked_reply_over_root_and_resolves_author() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        use nostr::key::Keys;
        let replier = Keys::generate();
        let root_author = Keys::generate().public_key();
        let parent_author = Keys::generate().public_key();
        let root_id = EventId::from_slice(&[0x01; 32]).unwrap();
        let parent_id = EventId::from_slice(&[0x02; 32]).unwrap();

        let reply = EventBuilder::new(Kind::TextNote, "great point")
            .tag(Tag::custom("e", [root_id.to_hex(), String::new(), "root".to_string(), root_author.to_hex()]))
            .tag(Tag::custom("e", [parent_id.to_hex(), "wss://relay.example".to_string(), "reply".to_string(), parent_author.to_hex()]))
            .finalize(&replier)
            .unwrap();

        let target = extract_reply_target(&reply).expect("should detect reply target");
        assert_eq!(target.parent_id, parent_id);
        assert_eq!(target.parent_author_hint, Some(parent_author));
        assert_eq!(target.relay_hint.as_deref(), Some("wss://relay.example"));
    }

    #[test]
    fn extract_reply_target_falls_back_to_root_and_positional_and_skips_root_posts() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        use nostr::key::Keys;
        let author = Keys::generate();
        let other = Keys::generate().public_key();
        let root_id = EventId::from_slice(&[0x0a; 32]).unwrap();
        let mid_id = EventId::from_slice(&[0x0b; 32]).unwrap();

        // Plain root note -> None
        let root_note = EventBuilder::new(Kind::TextNote, "hello")
            .finalize(&author)
            .unwrap();
        assert!(extract_reply_target(&root_note).is_none());

        // Direct reply with only a "root" marker + p-tag fallback
        let direct_reply = EventBuilder::new(Kind::TextNote, "replying to root")
            .tag(Tag::custom("e", [root_id.to_hex(), String::new(), "root".to_string()]))
            .tag(Tag::public_key(other))
            .finalize(&author)
            .unwrap();
        let target = extract_reply_target(&direct_reply).expect("direct reply");
        assert_eq!(target.parent_id, root_id);
        assert_eq!(target.parent_author_hint, Some(other));

        // Legacy positional reply (2 unmarked e tags -> last is parent)
        let positional_reply = EventBuilder::new(Kind::TextNote, "legacy reply")
            .tag(Tag::event(root_id))
            .tag(Tag::event(mid_id))
            .tag(Tag::public_key(other))
            .finalize(&author)
            .unwrap();
        let pos_target = extract_reply_target(&positional_reply).expect("positional reply");
        assert_eq!(pos_target.parent_id, mid_id);
        assert_eq!(pos_target.parent_author_hint, Some(other));
    }
}
