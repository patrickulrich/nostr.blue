//! Universal user content-policy gate & session-wide broadcast anti-spam (`A5`).
//!
//! Splits moderation policy into two clean layers:
//! 1. **Universal user-policy gate ([`evaluate_event_visibility`])**: pure,
//!    read-only check of author-verified live NIP-09 deletions, NIP-62 global
//!    vanishes, blocked author, blocked reposter, muted event ID, muted
//!    words/hashtags (exempting self-authored events), and NIP-36 content
//!    warnings. Applies identically across every vertical (notes, quoted
//!    embeds, articles, photos, videos, polls, communities, recipes,
//!    pinboards, wikis, marketplace).
//! 2. **Broadcast anti-spam gate ([`check_broadcast_spam`])**: session-wide
//!    [`DuplicateSpamWindow`] applied **only** to untrusted social-broadcast
//!    kinds (`TextNote`, `Repost`, `GenericRepost`, `Comment`, live chat `1311`)
//!    so structured verticals (recipes with >12 ingredient `#t` tags, calendar
//!    events/communities with >25 `p` tags, wikis, pinboards, marketplace
//!    listings) are never false-positived.
//!
//! Zero feature-gated imports so lean-core (`--no-default-features --features web`)
//! and `playstore` builds compile cleanly.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use nostr::event::{Event, Kind};
use nostrblue_protocol::anti_spam::{classify_spam, DuplicateSpamWindow, SpamVerdict};

/// Why an event is hidden by the universal content policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentHideReason {
    Deleted,
    Expired,
    Vanished,
    BlockedAuthor,
    BlockedReposter,
    MutedEvent,
    MutedWord,
}

/// Check if an event references any muted thread ID via lowercase `e` or
/// uppercase `E` tags (ignoring pure `"mention"` `e` tags).
pub fn event_references_muted_thread(event: &Event, muted_posts: &HashSet<String>) -> bool {
    if muted_posts.is_empty() {
        return false;
    }
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(kind) = slice.first().map(String::as_str) else {
            continue;
        };
        if kind != "e" && kind != "E" {
            continue;
        }
        if kind == "e" && slice.get(3).map(String::as_str) == Some("mention") {
            continue;
        }
        if let Some(raw_id) = slice.get(1)
            && crate::stores::nostr_client::is_post_muted_cached(raw_id, muted_posts)
                .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

/// Outcome of evaluating an event against user policy + NIP-36 sensitivity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisibilityDecision {
    Show,
    Sensitive(Option<String>),
    Hidden(ContentHideReason),
}

/// Session-wide duplicate-campaign anti-spam window for untrusted social
/// broadcasts. Cleared on logout via [`clear_session_spam_window`].
static SESSION_SPAM_WINDOW: LazyLock<Mutex<DuplicateSpamWindow>> =
    LazyLock::new(|| Mutex::new(DuplicateSpamWindow::default()));

/// Clear the session-wide anti-spam window (called on logout/account switch).
pub fn clear_session_spam_window() {
    *SESSION_SPAM_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = DuplicateSpamWindow::default();
    #[cfg(any(test, feature = "test-support"))]
    mark_spam_window_cleared_for_test();
}

#[cfg(any(test, feature = "test-support"))]
pub fn seed_session_spam_window_for_test(event: &Event) {
    SESSION_SPAM_TOUCHED.store(true, std::sync::atomic::Ordering::Release);
    let mut win = SESSION_SPAM_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ = classify_spam(event, false, &mut win);
}

#[cfg(any(test, feature = "test-support"))]
pub fn session_spam_window_is_empty_for_test() -> bool {
    !SESSION_SPAM_TOUCHED.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(any(test, feature = "test-support"))]
static SESSION_SPAM_TOUCHED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether `kind` is an untrusted social-broadcast kind eligible for
/// [`classify_spam`] heuristics. Structured vertical kinds (articles, recipes,
/// calendar events, communities, marketplace listings, pinboards, wikis, polls)
/// are intentionally exempt so legitimate tag-rich records are never hidden.
pub fn is_broadcast_spam_eligible_kind(kind: Kind) -> bool {
    matches!(
        kind.as_u16(),
        1 | 6 | 16 | 42 | 1111 | 1311
    )
}

/// Evaluate broadcast anti-spam against the session-wide window (mutating the
/// window ONLY for untrusted broadcast-eligible kinds; never call inside a
/// reactive `use_memo` render loop).
pub fn check_broadcast_spam(event: &Event, is_trusted: bool) -> SpamVerdict {
    if is_trusted || !is_broadcast_spam_eligible_kind(event.kind) {
        return SpamVerdict::Clean;
    }
    #[cfg(any(test, feature = "test-support"))]
    SESSION_SPAM_TOUCHED.store(true, std::sync::atomic::Ordering::Release);
    let mut win = SESSION_SPAM_WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    classify_spam(event, false, &mut win)
}

/// Pure read-only anti-spam check for render paths (checks structural
/// hashtag/mention spam without mutating the global session window).
pub fn check_broadcast_spam_readonly(event: &Event, is_trusted: bool) -> SpamVerdict {
    if is_trusted || !is_broadcast_spam_eligible_kind(event.kind) {
        return SpamVerdict::Clean;
    }
    let mut scratch = DuplicateSpamWindow::new(0);
    classify_spam(event, false, &mut scratch)
}

/// Reset test touch marker when `clear_session_spam_window` is called.
#[cfg(any(test, feature = "test-support"))]
pub fn mark_spam_window_cleared_for_test() {
    SESSION_SPAM_TOUCHED.store(false, std::sync::atomic::Ordering::Release);
}

/// Pure universal user-policy visibility gate applicable to every vertical.
///
/// Checks, in priority order:
/// 1. Author-verified live NIP-09 deletion tombstone (`event_cache::is_event_deleted_peek`)
/// 2. Live NIP-62 global vanish (`event_cache::is_author_vanished_peek`)
/// 3. Blocked author or blocked reposter
/// 4. Muted event ID
/// 5. Muted words / hashtags (exempting self-authored events)
/// 6. NIP-36 `content-warning` sensitivity
pub fn evaluate_event_visibility(
    event: &Event,
    reposter_hex: Option<&str>,
    viewer_pubkey_hex: Option<&str>,
    blocked_users: &HashSet<String>,
    muted_posts: &HashSet<String>,
    muted_words: &HashSet<String>,
) -> VisibilityDecision {
    let empty_hashtags = HashSet::new();
    evaluate_event_visibility_with_hashtags(
        event,
        reposter_hex,
        viewer_pubkey_hex,
        blocked_users,
        muted_posts,
        muted_words,
        &empty_hashtags,
    )
}

/// Same as [`evaluate_event_visibility`], additionally checking NIP-51 `t`
/// muted hashtags separately from plain-text `muted_words`.
pub fn evaluate_event_visibility_with_hashtags(
    event: &Event,
    reposter_hex: Option<&str>,
    viewer_pubkey_hex: Option<&str>,
    blocked_users: &HashSet<String>,
    muted_posts: &HashSet<String>,
    muted_words: &HashSet<String>,
    muted_hashtags: &HashSet<String>,
) -> VisibilityDecision {
    if nostrblue_protocol::event::is_event_expired_at(event, crate::platform::timestamp::now_secs())
    {
        return VisibilityDecision::Hidden(ContentHideReason::Expired);
    }
    if event.kind != Kind::EventDeletion {
        if crate::stores::event_cache::is_event_deleted_peek(&event.id, &event.pubkey) {
            return VisibilityDecision::Hidden(ContentHideReason::Deleted);
        }
        if let Some(coord_key) = crate::stores::event_cache::CoordinateKey::from_event(event)
            && crate::stores::event_cache::is_coordinate_deleted_peek(
                &coord_key,
                event.created_at.as_secs(),
            )
        {
            return VisibilityDecision::Hidden(ContentHideReason::Deleted);
        }
    }
    if event.kind.as_u16() != 62
        && crate::stores::event_cache::is_author_vanished_peek(
            &event.pubkey,
            event.created_at.as_secs(),
        )
    {
        return VisibilityDecision::Hidden(ContentHideReason::Vanished);
    }
    let author_hex = event.pubkey.to_hex();
    if crate::stores::nostr_client::is_user_blocked_cached(&author_hex, blocked_users)
        .unwrap_or(false)
    {
        return VisibilityDecision::Hidden(ContentHideReason::BlockedAuthor);
    }
    if let Some(rpk) = reposter_hex
        && crate::stores::nostr_client::is_user_blocked_cached(rpk, blocked_users).unwrap_or(false)
    {
        return VisibilityDecision::Hidden(ContentHideReason::BlockedReposter);
    }
    let event_hex = event.id.to_hex();
    if crate::stores::nostr_client::is_post_muted_cached(&event_hex, muted_posts).unwrap_or(false)
        || event_references_muted_thread(event, muted_posts)
    {
        return VisibilityDecision::Hidden(ContentHideReason::MutedEvent);
    }
    let is_self = viewer_pubkey_hex.is_some_and(|me| me.eq_ignore_ascii_case(&author_hex));
    if !is_self {
        let hashtags: Vec<String> = event
            .tags
            .iter()
            .filter(|tag| tag.kind() == "t")
            .filter_map(|tag| tag.content().map(str::to_string))
            .collect();
        if !muted_words.is_empty()
            && crate::utils::content_filter::contains_muted_word(
                &event.content,
                &hashtags,
                muted_words,
            )
        {
            return VisibilityDecision::Hidden(ContentHideReason::MutedWord);
        }
        if !muted_hashtags.is_empty()
            && crate::utils::content_filter::contains_muted_hashtag(&hashtags, muted_hashtags)
        {
            return VisibilityDecision::Hidden(ContentHideReason::MutedWord);
        }
        if crate::stores::social::lists_store::match_subscribed_mute_word(&event.content, &hashtags)
            .is_some()
        {
            return VisibilityDecision::Hidden(ContentHideReason::MutedWord);
        }
    }
    if let Some(reason) = crate::utils::nip36::get_content_warning(&event.tags) {
        return VisibilityDecision::Sensitive(reason);
    }
    VisibilityDecision::Show
}

/// Reactive Dioxus hook applying [`evaluate_event_visibility`] (live O(1)
/// NIP-09/NIP-62 tombstones + user mute/block/muted-word lists + NIP-36
/// content warning) to any vertical event card (`ArticleCard`, etc.).
pub fn use_event_visibility(event: Event) -> dioxus::prelude::Memo<VisibilityDecision> {
    use dioxus::prelude::*;
    use crate::stores::nostr_client;

    use_effect(move || {
        let _auth = crate::stores::auth_store::AUTH_STATE.read();
        let _client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let _has_signer = *nostr_client::HAS_SIGNER.read();
        let _user_relays = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let _inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
        nostr_client::ensure_mute_list_hydrated();
    });

    use_memo(use_reactive!(|(event,)| {
        if nostrblue_protocol::event::is_event_expired_at(
            &event,
            crate::platform::timestamp::now_secs(),
        ) {
            return VisibilityDecision::Hidden(ContentHideReason::Expired);
        }
        if event.kind != Kind::EventDeletion {
            if crate::stores::event_cache::is_event_deleted_tracked(&event.id, &event.pubkey) {
                return VisibilityDecision::Hidden(ContentHideReason::Deleted);
            }
            if let Some(coord_key) = crate::stores::event_cache::CoordinateKey::from_event(&event)
                && crate::stores::event_cache::is_coordinate_deleted_tracked(
                    &coord_key,
                    event.created_at.as_secs(),
                )
            {
                return VisibilityDecision::Hidden(ContentHideReason::Deleted);
            }
        }
        if event.kind.as_u16() != 62
            && crate::stores::event_cache::is_author_vanished_tracked(
                &event.pubkey,
                event.created_at.as_secs(),
            )
        {
            return VisibilityDecision::Hidden(ContentHideReason::Vanished);
        }
        let current_pk = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
        let inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
        let _mute_set_ver = *crate::stores::social::lists_store::MUTE_SET_INDEX_VERSION.read();
        let cached = nostr_client::MUTE_LIST_CACHE.read().clone();
        let global_cache = match (&current_pk, &cached) {
            (Some(pk), Some(entry))
                if entry.pubkey == *pk && entry.invalidate_token == inv_tok =>
            {
                Some(entry)
            }
            _ => None,
        };
        let empty = HashSet::new();
        let (blocked, muted, words, hashtags): (
            &HashSet<String>,
            &HashSet<String>,
            &HashSet<String>,
            &HashSet<String>,
        ) = match global_cache {
            Some(entry) => (
                entry.blocked_users.as_ref(),
                entry.muted_posts.as_ref(),
                entry.muted_words.as_ref(),
                entry.muted_hashtags.as_ref(),
            ),
            None => (&empty, &empty, &empty, &empty),
        };
        evaluate_event_visibility_with_hashtags(
            &event,
            None,
            current_pk.as_deref(),
            blocked,
            muted,
            words,
            hashtags,
        )
    }))
}

/// Lightweight reactive visibility hook for vertical card structs that store
/// parsed metadata (`event_id`, `author_pubkey`, `created_at`, `text`) instead
/// of a full [`Event`]. Enforces the same live O(1) NIP-09 deletion, NIP-62
/// vanish, blocked author, muted event ID, and muted-word gates.
pub fn use_metadata_visibility(
    event_id_hex: String,
    author_pubkey_hex: String,
    created_at_secs: u64,
    text_for_mute_words: String,
) -> dioxus::prelude::Memo<VisibilityDecision> {
    use dioxus::prelude::*;
    use crate::stores::nostr_client;

    use_effect(move || {
        let _auth = crate::stores::auth_store::AUTH_STATE.read();
        let _client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let _has_signer = *nostr_client::HAS_SIGNER.read();
        let _user_relays = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let _inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
        nostr_client::ensure_mute_list_hydrated();
    });

    use_memo(use_reactive!(|(
        event_id_hex,
        author_pubkey_hex,
        created_at_secs,
        text_for_mute_words,
    )| {
        if let (Ok(eid), Ok(pk)) = (
            nostr::event::EventId::from_hex(&event_id_hex),
            nostr::key::PublicKey::parse(&author_pubkey_hex),
        ) {
            if crate::stores::event_cache::is_event_deleted_tracked(&eid, &pk) {
                return VisibilityDecision::Hidden(ContentHideReason::Deleted);
            }
            if crate::stores::event_cache::is_author_vanished_tracked(&pk, created_at_secs) {
                return VisibilityDecision::Hidden(ContentHideReason::Vanished);
            }
        } else if let Ok(pk) = nostr::key::PublicKey::parse(&author_pubkey_hex)
            && crate::stores::event_cache::is_author_vanished_tracked(&pk, created_at_secs)
        {
            return VisibilityDecision::Hidden(ContentHideReason::Vanished);
        }

        let current_pk = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
        let inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
        let _mute_set_ver = *crate::stores::social::lists_store::MUTE_SET_INDEX_VERSION.read();
        let cached = nostr_client::MUTE_LIST_CACHE.read().clone();
        let global_cache = match (&current_pk, &cached) {
            (Some(pk), Some(entry))
                if entry.pubkey == *pk && entry.invalidate_token == inv_tok =>
            {
                Some(entry)
            }
            _ => None,
        };
        let empty = HashSet::new();
        let (blocked, muted, words): (&HashSet<String>, &HashSet<String>, &HashSet<String>) =
            match global_cache {
                Some(entry) => (
                    entry.blocked_users.as_ref(),
                    entry.muted_posts.as_ref(),
                    entry.muted_words.as_ref(),
                ),
                None => (&empty, &empty, &empty),
            };
        if nostr_client::is_user_blocked_cached(&author_pubkey_hex, blocked).unwrap_or(false) {
            return VisibilityDecision::Hidden(ContentHideReason::BlockedAuthor);
        }
        if !event_id_hex.is_empty()
            && nostr_client::is_post_muted_cached(&event_id_hex, muted).unwrap_or(false)
        {
            return VisibilityDecision::Hidden(ContentHideReason::MutedEvent);
        }
        let is_self = current_pk
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&author_pubkey_hex));
        if !is_self && !text_for_mute_words.is_empty() {
            if !words.is_empty()
                && crate::utils::content_filter::contains_muted_word(
                    &text_for_mute_words,
                    &[],
                    words,
                )
            {
                return VisibilityDecision::Hidden(ContentHideReason::MutedWord);
            }
            if crate::stores::social::lists_store::match_subscribed_mute_word(
                &text_for_mute_words,
                &[],
            )
            .is_some()
            {
                return VisibilityDecision::Hidden(ContentHideReason::MutedWord);
            }
        }
        VisibilityDecision::Show
    }))
}

/// Convenience helper for components checking whether a [`VisibilityDecision`]
/// should suppress rendering.
pub fn is_hidden(decision: &VisibilityDecision) -> bool {
    matches!(decision, VisibilityDecision::Hidden(_))
}

/// Non-reactive synchronous check against the cached mute/block list for the
/// current account. Safe to call from background ingest pumps and async tasks.
pub fn is_author_blocked_cached(pubkey_hex: &str) -> bool {
    use dioxus::prelude::ReadableExt;
    let current_pk = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
    let inv_tok = *crate::stores::nostr_client::MUTE_BLOCK_INVALIDATE.peek();
    let cached = crate::stores::nostr_client::MUTE_LIST_CACHE.peek().clone();
    let Some(entry) = (match (&current_pk, &cached) {
        (Some(pk), Some(entry)) if entry.pubkey == *pk && entry.invalidate_token == inv_tok => {
            Some(entry)
        }
        _ => None,
    }) else {
        return false;
    };
    crate::stores::nostr_client::is_user_blocked_cached(pubkey_hex, entry.blocked_users.as_ref())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn universal_policy_filters_vertical_kinds_and_exempts_structured_kinds_from_spam() {
        let author = Keys::generate();
        let blocked = HashSet::from([author.public_key().to_hex()]);
        let empty = HashSet::new();

        // Article (30023) from blocked author -> Hidden(BlockedAuthor).
        let article = EventBuilder::new(Kind::LongFormTextNote, "long essay")
            .tag(Tag::identifier("essay-1"))
            .finalize(&author)
            .unwrap();
        assert_eq!(
            evaluate_event_visibility(&article, None, None, &blocked, &empty, &empty),
            VisibilityDecision::Hidden(ContentHideReason::BlockedAuthor)
        );

        // Recipe (30078) with 20 ingredient `#t` tags must NOT trigger broadcast spam!
        let mut recipe_tags = vec![Tag::identifier("pasta")];
        for i in 0..20 {
            recipe_tags.push(Tag::custom("t", [format!("ingredient-{i}")]));
        }
        let recipe = EventBuilder::new(Kind::ApplicationSpecificData, "pasta recipe")
            .tags(recipe_tags)
            .finalize(&author)
            .unwrap();
        assert_eq!(check_broadcast_spam(&recipe, false), SpamVerdict::Clean);

        // Marketplace listing (30402) and community (34550) are also exempt.
        assert!(!is_broadcast_spam_eligible_kind(Kind::Custom(30402)));
        assert!(!is_broadcast_spam_eligible_kind(Kind::Custom(34550)));
        assert!(!is_broadcast_spam_eligible_kind(Kind::Custom(31922)));
        assert!(is_broadcast_spam_eligible_kind(Kind::TextNote));
        assert!(is_broadcast_spam_eligible_kind(Kind::Comment));

        // Self-authored events are exempt from muted words.
        let muted_words = HashSet::from(["secretword".to_string()]);
        let own_note = EventBuilder::new(Kind::TextNote, "contains secretword")
            .finalize(&author)
            .unwrap();
        assert_eq!(
            evaluate_event_visibility(
                &own_note,
                None,
                Some(&author.public_key().to_hex()),
                &empty,
                &empty,
                &muted_words
            ),
            VisibilityDecision::Show
        );
        assert_eq!(
            evaluate_event_visibility(&own_note, None, None, &empty, &empty, &muted_words),
            VisibilityDecision::Hidden(ContentHideReason::MutedWord)
        );
    }
}
