//! Whether a card is left out of the feed: its post is muted, its author
//! is blocked, or it carries a muted word.

use crate::stores::nostr_client;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::rc::Rc;

/// Why a card is left out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HiddenReason {
    BlockedUser,
    MutedPost,
    MutedWord,
}

impl HiddenReason {
    /// What the card says in place of the post.
    pub fn label(self) -> &'static str {
        match self {
            HiddenReason::BlockedUser => "Post from blocked user",
            HiddenReason::MutedPost => "Muted post",
            HiddenReason::MutedWord => "Contains muted word",
        }
    }
}

/// Why the card is hidden. A blocked author is named before a muted post,
/// and a muted post before a muted word.
fn hidden_reason(
    is_author_blocked: bool,
    is_muted: bool,
    is_word_filtered: bool,
) -> Option<HiddenReason> {
    if is_author_blocked {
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
    /// the reader has not asked to see it.
    pub fn hidden(&self) -> bool {
        self.hidden_reason().is_some() && !*self.show_hidden_anyway.read()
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
    let mut is_muted = use_signal(|| None::<bool>);
    let mut is_author_blocked = use_signal(|| None::<bool>);
    let mut is_word_filtered = use_signal(|| None::<bool>);
    let my_pubkey_for_filter = crate::stores::auth_store::get_pubkey().unwrap_or_default();
    let content_for_word_filter = content;
    let hashtags_for_word_filter = hashtags;
    let event_id_mute_check = event_id;
    let author_pubkey_block_check = author_pubkey;

    use_effect(use_reactive!(|(
        cached_muted_posts,
        cached_blocked_users,
        cached_muted_words,
        event_id_mute_check,
        author_pubkey_block_check,
    )| {
        let event_id = event_id_mute_check.clone();
        let author_pubkey = author_pubkey_block_check.clone();
        let need_global = cached_muted_posts.is_none()
            || cached_blocked_users.is_none()
            || cached_muted_words.is_none();

        let global_cache = if need_global {
            let current_pk = crate::stores::auth_store::AUTH_STATE.read().pubkey.clone();
            let _client_ready = *nostr_client::CLIENT_INITIALIZED.read();
            let _inv_tok = *nostr_client::MUTE_BLOCK_INVALIDATE.read();
            let cached = nostr_client::MUTE_LIST_CACHE.read().clone();
            match (&current_pk, &cached) {
                (Some(pk), Some(entry)) if entry.pubkey == *pk => cached,
                (Some(_), _) => {
                    nostr_client::ensure_mute_list_hydrated();
                    None
                }
                (None, _) => None,
            }
        } else {
            None
        };

        let muted = if let Some(ref muted_set) = cached_muted_posts {
            nostr_client::is_post_muted_cached(&event_id, muted_set).unwrap_or(false)
        } else if let Some(ref global) = global_cache {
            nostr_client::is_post_muted_cached(&event_id, &global.muted_posts).unwrap_or(false)
        } else {
            false
        };
        if *is_muted.peek() != Some(muted) {
            is_muted.set(Some(muted));
        }

        let blocked = if let Some(ref blocked_set) = cached_blocked_users {
            nostr_client::is_user_blocked_cached(&author_pubkey, blocked_set).unwrap_or(false)
        } else if let Some(ref global) = global_cache {
            nostr_client::is_user_blocked_cached(&author_pubkey, &global.blocked_users)
                .unwrap_or(false)
        } else {
            false
        };
        if *is_author_blocked.peek() != Some(blocked) {
            is_author_blocked.set(Some(blocked));
        }

        let word_filtered = if author_pubkey == my_pubkey_for_filter {
            false
        } else if let Some(ref words_set) = cached_muted_words {
            crate::utils::content_filter::contains_muted_word(
                &content_for_word_filter,
                &hashtags_for_word_filter,
                words_set,
            )
        } else if let Some(ref global) = global_cache {
            crate::utils::content_filter::contains_muted_word(
                &content_for_word_filter,
                &hashtags_for_word_filter,
                &global.muted_words,
            )
        } else {
            false
        };
        if *is_word_filtered.peek() != Some(word_filtered) {
            is_word_filtered.set(Some(word_filtered));
        }
    }));

    let reason = use_memo(move || {
        hidden_reason(
            is_author_blocked.read().unwrap_or(false),
            is_muted.read().unwrap_or(false),
            is_word_filtered.read().unwrap_or(false),
        )
    });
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
            hidden_reason(true, true, true),
            Some(HiddenReason::BlockedUser)
        );
        assert_eq!(hidden_reason(false, true, true), Some(HiddenReason::MutedPost));
        assert_eq!(
            hidden_reason(false, false, true),
            Some(HiddenReason::MutedWord)
        );
        assert_eq!(hidden_reason(false, false, false), None);
    }

    /// Each reason has its own line for the card.
    #[test]
    fn every_reason_says_something_different() {
        let labels = [
            HiddenReason::BlockedUser.label(),
            HiddenReason::MutedPost.label(),
            HiddenReason::MutedWord.label(),
        ];
        for (index, label) in labels.iter().enumerate() {
            assert!(!label.is_empty());
            assert!(!labels[..index].contains(label));
        }
    }
}
