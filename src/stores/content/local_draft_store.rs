//! Drafts kept on the device while they are being written — a note, a
//! topic post, a calendar event. One per account (and per context, for a
//! note's), under a key of the store's own, in the platform's key–value
//! storage, for [`DRAFT_EXPIRY_SECS`].

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::marker::PhantomData;

/// How long a draft waits for its writer to come back. One older than this
/// is deleted when it is next read.
pub const DRAFT_EXPIRY_SECS: u64 = 7 * 24 * 60 * 60;

/// A draft knows when it was last saved.
pub trait Draft {
    fn saved_at(&self) -> u64;
}

/// One kind of draft, under the keys `<prefix>_<scope>`: the scope names
/// the draft's owner — an account, and whatever else tells two of the
/// account's drafts apart.
pub struct LocalDraftStore<T> {
    prefix: &'static str,
    drafts: PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned + Draft> LocalDraftStore<T> {
    pub const fn new(prefix: &'static str) -> Self {
        Self {
            prefix,
            drafts: PhantomData,
        }
    }

    /// The key of the `scope`'s draft.
    pub fn key(&self, scope: &[&str]) -> String {
        let mut key = self.prefix.to_string();
        for part in scope {
            key.push('_');
            key.push_str(part);
        }
        key
    }

    /// Keep `draft` for `scope`, replacing what was kept.
    pub fn save(&self, scope: &[&str], draft: &T) {
        let _ = crate::platform::storage::set(&self.key(scope), draft);
    }

    /// The draft kept for `scope`: `None` when there is none — and when it
    /// expired, which is when it is deleted.
    pub fn read(&self, scope: &[&str]) -> Option<T> {
        let key = self.key(scope);
        let draft: T = crate::platform::storage::get(&key).ok()?;
        if Self::is_expired(&draft, crate::platform::timestamp::now_secs()) {
            let _ = crate::platform::storage::delete(&key);
            return None;
        }
        Some(draft)
    }

    /// Forget the draft kept for `scope`.
    pub fn clear(&self, scope: &[&str]) {
        let _ = crate::platform::storage::delete(&self.key(scope));
    }

    /// Whether `draft` has waited longer than [`DRAFT_EXPIRY_SECS`] as of `now`.
    pub fn is_expired(draft: &T, now: u64) -> bool {
        now.saturating_sub(draft.saved_at()) > DRAFT_EXPIRY_SECS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, serde::Deserialize)]
    struct Kept(u64);

    impl Draft for Kept {
        fn saved_at(&self) -> u64 {
            self.0
        }
    }

    const STORE: LocalDraftStore<Kept> = LocalDraftStore::new("kept_draft");

    #[test]
    fn the_scope_is_the_key_after_the_prefix() {
        assert_eq!(STORE.key(&["alice"]), "kept_draft_alice");
        assert_eq!(STORE.key(&["alice", "reply"]), "kept_draft_alice_reply");
        assert_eq!(STORE.key(&[]), "kept_draft");
    }

    /// Seven days to the second is still kept; one second more is not.
    #[test]
    fn a_draft_expires_after_seven_days() {
        let saved_at = 1_700_000_000;
        let draft = Kept(saved_at);
        assert!(!LocalDraftStore::is_expired(&draft, saved_at), "just saved");
        assert!(!LocalDraftStore::is_expired(&draft, saved_at + 1));
        assert!(
            !LocalDraftStore::is_expired(&draft, saved_at + DRAFT_EXPIRY_SECS),
            "exactly seven days is kept"
        );
        assert!(LocalDraftStore::is_expired(&draft, saved_at + DRAFT_EXPIRY_SECS + 1));
        // A clock that went backwards keeps the draft.
        assert!(!LocalDraftStore::is_expired(&draft, saved_at - 60));
    }
}
