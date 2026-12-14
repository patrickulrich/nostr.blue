use crate::stores::profiles;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

/// A component's view of one author's profile metadata (kind 0).
///
/// Subscribes O(1) strictly to this pubkey's hashed child selector in
/// [`profiles::PROFILE_REGISTRY`] (never the coarse global
/// `PROFILE_CACHE_VERSION`), so unrelated profile arrivals cause zero
/// re-renders. A missing or sparse profile is enqueued for the app-shell
/// coalesced batch drain.
pub fn use_author_metadata(pubkey: String) -> Signal<Option<Metadata>> {
    let pubkey_for_seed = pubkey.clone();
    let mut metadata = use_signal(move || profiles::get_profile(&pubkey_for_seed));
    use_effect(use_reactive(&pubkey, move |pk: String| {
        if pk.is_empty() {
            return;
        }
        // O(1) per-pubkey reactive read via `PROFILE_REGISTRY` SelectorScope.
        match profiles::get_profile_tracked(&pk) {
            Some(p) => {
                let sparse = !profiles::metadata_has_identity(&p);
                if *metadata.peek() != Some(p.clone()) {
                    metadata.set(Some(p));
                }
                if sparse {
                    profiles::queue_profile_request(pk);
                }
            }
            None => {
                if metadata.peek().is_some() {
                    metadata.set(None);
                }
                profiles::queue_profile_request(pk);
            }
        }
    }));
    metadata
}
