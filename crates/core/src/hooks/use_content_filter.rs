//! Whether a card is left out of the feed: its post is muted, its author
//! is blocked, or it carries a muted word.

use crate::stores::nostr_client;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::rc::Rc;

/// Why a card is left out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HiddenReason {
    Deleted,
    Expired,
    Vanished,
    BlockedUser,
    MutedPost,
    MutedWord,
    SubscribedMuteSet,
}

impl HiddenReason {
    /// What the card says in place of the post.
    pub fn label(self) -> &'static str {
        match self {
            HiddenReason::Deleted => "Post deleted by author",
            HiddenReason::Expired => "Post expired",
            HiddenReason::Vanished => "Author vanished",
            HiddenReason::BlockedUser => "Post from blocked user",
            HiddenReason::MutedPost => "Muted post",
            HiddenReason::MutedWord => "Contains muted word",
            HiddenReason::SubscribedMuteSet => "Hidden by subscribed Mute Set",
        }
    }

    /// Whether the user may click "Show anyway" to reveal this card.
    pub fn allow_reveal(self) -> bool {
        !matches!(
            self,
            HiddenReason::Deleted | HiddenReason::Expired | HiddenReason::Vanished
        )
    }
}

/// Why the card is hidden. Live author-verified deletion/vanish take priority
/// over user mute/block lists, followed by blocked author, muted post, and
/// muted word.
fn hidden_reason(
    is_deleted: bool,
    is_vanished: bool,
    is_author_blocked: bool,
    is_muted: bool,
    is_word_filtered: bool,
) -> Option<HiddenReason> {
    if is_deleted {
        Some(HiddenReason::Deleted)
    } else if is_vanished {
        Some(HiddenReason::Vanished)
    } else if is_author_blocked {
        Some(HiddenReason::BlockedUser)
    } else if is_muted {
        Some(HiddenReason::MutedPost)
    } else if is_word_filtered {
        Some(HiddenReason::MutedWord)
    } else {
        None
    }
}

/// A card's place in the feed: shown, hidden, or shown although hidden.
#[derive(Clone, PartialEq)]
pub struct ContentFilter {
    hidden_reason: Memo<Option<HiddenReason>>,
    show_hidden_anyway: Signal<bool>,
}

impl ContentFilter {
    /// Whether the card is hidden now: there is a reason to hide it, and
    /// either the reason cannot be revealed (deleted/vanished) or the reader
    /// has not asked to see it.
    pub fn hidden(&self) -> bool {
        match self.hidden_reason() {
            None => false,
            Some(reason) if !reason.allow_reveal() => true,
            Some(_) => !*self.show_hidden_anyway.read(),
        }
    }

    /// Why the card is hidden, when it is.
    pub fn hidden_reason(&self) -> Option<HiddenReason> {
        *self.hidden_reason.read()
    }

    /// Show the post although there is a reason to hide it.
    pub fn show_anyway(&self) {
        let mut show_hidden_anyway = self.show_hidden_anyway;
        show_hidden_anyway.set(true);
    }
}

/// Whether the card for a post is left out of the feed.
///
/// The lists the caller already has (`cached_muted_posts`,
/// `cached_blocked_users`, `cached_muted_words`, from
/// `use_mute_block_cache`) answer at once; a list the caller does not
/// have is looked up on the relays. The reader's own posts are never
/// hidden for a muted word.
#[allow(clippy::too_many_arguments)]
pub fn use_content_filter(
    event_id: String,
    author_pubkey: String,
    content: String,
    hashtags: Vec<String>,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
) -> ContentFilter {
    use_content_filter_with_reposter(
        event_id,
        author_pubkey,
        None,
        content,
        hashtags,
        cached_muted_posts,
        cached_blocked_users,
        cached_muted_words,
    )
}

/// Like [`use_content_filter`], and also hides reposted notes when the
/// reposter (`reposter_pubkey`) is on the user's blocked list.
#[allow(clippy::too_many_arguments)]
pub fn use_content_filter_with_reposter(
    event_id: String,
    author_pubkey: String,
    reposter_pubkey: Option<String>,
    content: String,
    hashtags: Vec<String>,
    cached_muted_posts: Option<Rc<HashSet<String>>>,
    cached_blocked_users: Option<Rc<HashSet<String>>>,
    cached_muted_words: Option<Rc<HashSet<String>>>,
) -> ContentFilter {
    let my_pubkey_for_filter = crate::stores::auth_store::get_pubkey().unwrap_or_default();
    let need_global_initial = cached_muted_posts.is_none()
        || cached_blocked_users.is_none()
        || cached_muted_words.is_none();

    // Hydrate `MUTE_LIST_CACHE` inside an effect (never inside `use_memo` render)
    // ONLY when the caller did not supply cached mute/block lists. Avoiding
    // those 5 global signal reads when `need_global_initial == false` prevents
    // hundreds of redundant per-card reactive subscriptions on Home & Profile.
    use_effect(move || {
        if !need_global_initial {
            return;
        }
        let _auth = crate::stores::auth_store::AUTH_STATE.read();
        let _client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let _has_signer = *nostr_client::HAS_SIGNER.read();
        let _user_relays = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let _inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
        nostr_client::ensure_mute_list_hydrated();
    });

    // Compute hidden reason synchronously on frame 1 inside `use_memo` so
    // muted posts, blocked authors, and muted-word matches never flash visibly
    // for a frame waiting on a post-render `use_effect`.
    let reason = use_memo(use_reactive!(|(
        cached_muted_posts,
        cached_blocked_users,
        cached_muted_words,
        event_id,
        author_pubkey,
        reposter_pubkey,
        content,
        hashtags,
        my_pubkey_for_filter,
    )| {
        let parsed_event_id = nostr::event::EventId::from_hex(&event_id).ok();
        let parsed_author_pk = nostr::key::PublicKey::from_hex(&author_pubkey).ok();
        let cached_note = parsed_event_id
            .as_ref()
            .and_then(crate::stores::event_cache::peek_note);
        if let Some(ref note) = cached_note
            && nostrblue_protocol::event::is_event_expired_at(
                &note.event,
                crate::platform::timestamp::now_secs(),
            )
        {
            return Some(HiddenReason::Expired);
        }
        let mut is_deleted = match (parsed_event_id.as_ref(), parsed_author_pk.as_ref()) {
            (Some(eid), Some(pk)) => crate::stores::event_cache::is_event_deleted_tracked(eid, pk),
            _ => false,
        };
        // Check addressable/replaceable coordinate deletion (`a`-tag NIP-09) without
        // adding any reactive subscription on regular `kind:1` notes (`from_event` is `None`).
        if !is_deleted
            && let Some(ref note) = cached_note
            && let Some(coord_key) =
                crate::stores::event_cache::CoordinateKey::from_event(&note.event)
            && crate::stores::event_cache::is_coordinate_deleted_tracked(
                &coord_key,
                note.event.created_at.as_secs(),
            )
        {
            is_deleted = true;
        }
        let is_vanished = parsed_author_pk.as_ref().is_some_and(|pk| {
            crate::stores::event_cache::is_author_vanished_for_card_tracked(
                parsed_event_id.as_ref(),
                pk,
            )
        });

        let need_global = cached_muted_posts.is_none()
            || cached_blocked_users.is_none()
            || cached_muted_words.is_none();

        let global_cache = if need_global {
            let current_pk = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
            let inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
            let cached = nostr_client::MUTE_LIST_CACHE.read().clone();
            match (&current_pk, &cached) {
                (Some(pk), Some(entry))
                    if entry.pubkey == *pk && entry.invalidate_token == inv_tok =>
                {
                    cached
                }
                _ => None,
            }
        } else {
            None
        };

        let active_muted_posts: Option<&HashSet<String>> = if let Some(ref set) = cached_muted_posts
        {
            Some(set.as_ref())
        } else {
            global_cache.as_ref().map(|g| g.muted_posts.as_ref())
        };
        let muted = active_muted_posts.is_some_and(|muted_set| {
            nostr_client::is_post_muted_cached(&event_id, muted_set).unwrap_or(false)
                || cached_note.as_ref().is_some_and(|note| {
                    crate::stores::social::content_policy::event_references_muted_thread(
                        &note.event,
                        muted_set,
                    )
                })
        });

        let is_pk_blocked = |pk: &str| {
            if let Some(ref blocked_set) = cached_blocked_users {
                nostr_client::is_user_blocked_cached(pk, blocked_set).unwrap_or(false)
            } else if let Some(ref global) = global_cache {
                nostr_client::is_user_blocked_cached(pk, &global.blocked_users).unwrap_or(false)
            } else {
                false
            }
        };
        let blocked = is_pk_blocked(&author_pubkey)
            || reposter_pubkey.as_deref().is_some_and(is_pk_blocked);

        let _mute_set_ver = *crate::stores::social::lists_store::MUTE_SET_INDEX_VERSION.read();
        let word_filtered = if author_pubkey == my_pubkey_for_filter {
            false
        } else {
            let word_hit = if let Some(ref words_set) = cached_muted_words {
                crate::utils::content_filter::contains_muted_word(&content, &hashtags, words_set)
            } else if let Some(ref global) = global_cache {
                crate::utils::content_filter::contains_muted_word(
                    &content,
                    &hashtags,
                    &global.muted_words,
                )
            } else {
                false
            };
            if word_hit {
                true
            } else if !hashtags.is_empty() {
                // Separate NIP-51 `t` muted-hashtag check without adding extra signal
                // subscriptions when caller already supplied cached sets.
                if let Some(ref global) = global_cache {
                    crate::utils::content_filter::contains_muted_hashtag(
                        &hashtags,
                        &global.muted_hashtags,
                    )
                } else {
                    nostr_client::MUTE_LIST_CACHE.peek().as_ref().is_some_and(|g| {
                        crate::utils::content_filter::contains_muted_hashtag(
                            &hashtags,
                            &g.muted_hashtags,
                        )
                    })
                }
            } else {
                false
            }
        };

        if let Some(base) = hidden_reason(is_deleted, is_vanished, blocked, muted, word_filtered) {
            return Some(base);
        }
        if author_pubkey != my_pubkey_for_filter
            && crate::stores::social::lists_store::match_subscribed_mute_word(&content, &hashtags)
                .is_some()
        {
            return Some(HiddenReason::SubscribedMuteSet);
        }
        None
    }));
    let show_hidden_anyway = use_signal(|| false);
    ContentFilter {
        hidden_reason: reason,
        show_hidden_anyway,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blocked author is named before a muted post, a muted post
    /// before a muted word, and a post with nothing against it is not
    /// hidden at all.
    #[test]
    fn the_first_reason_wins() {
        assert_eq!(
            hidden_reason(true, true, true, true, true),
            Some(HiddenReason::Deleted)
        );
        assert_eq!(
            hidden_reason(false, true, true, true, true),
            Some(HiddenReason::Vanished)
        );
        assert_eq!(
            hidden_reason(false, false, true, true, true),
            Some(HiddenReason::BlockedUser)
        );
        assert_eq!(
            hidden_reason(false, false, false, true, true),
            Some(HiddenReason::MutedPost)
        );
        assert_eq!(
            hidden_reason(false, false, false, false, true),
            Some(HiddenReason::MutedWord)
        );
        assert_eq!(hidden_reason(false, false, false, false, false), None);
    }

    /// Each reason has its own line for the card.
    #[test]
    fn every_reason_says_something_different() {
        let labels = [
            HiddenReason::Deleted.label(),
            HiddenReason::Vanished.label(),
            HiddenReason::BlockedUser.label(),
            HiddenReason::MutedPost.label(),
            HiddenReason::MutedWord.label(),
        ];
        for (index, label) in labels.iter().enumerate() {
            assert!(!label.is_empty());
            assert!(!labels[..index].contains(label));
        }
        assert!(!HiddenReason::Deleted.allow_reveal());
        assert!(!HiddenReason::Vanished.allow_reveal());
        assert!(HiddenReason::BlockedUser.allow_reveal());
    }
}
