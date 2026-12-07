use crate::stores::profiles;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

/// A component's view of one author's profile metadata (kind 0).
///
/// Seeded from the profile cache at mount, so the first paint already carries
/// cached metadata and nothing is written during render, and kept current by
/// an effect that re-runs when the cache content changes — the effect, not the
/// component body, subscribes to `PROFILE_CACHE_VERSION`.
///
/// A missing profile is enqueued for the app-shell batch drain (one request
/// per batch of pubkeys) instead of being fetched with one request per
/// component.
pub fn use_author_metadata(pubkey: String) -> Signal<Option<Metadata>> {
    let pubkey_for_seed = pubkey.clone();
    let mut metadata = use_signal(move || profiles::get_profile(&pubkey_for_seed));
    use_effect(use_reactive(&pubkey, move |pk: String| {
        // The version is read *inside* the effect — only the effect re-runs
        // on a bump — and its guard is dropped at the end of this line, before
        // `queue_profile_request` -> `bump_cache_version` -> `with_mut` could
        // alias it.
        let _version = *profiles::PROFILE_CACHE_VERSION.read();
        if pk.is_empty() {
            return;
        }
        match profiles::get_profile(&pk) {
            Some(p) => {
                // A sparse cached entry (no renderable identity) renders
                // as-is but still gets a background refresh; the queue's
                // dedup and exhaustion guards keep this cheap.
                let sparse = !profiles::metadata_has_identity(&p);
                // Equality-guarded: every bump used to re-render the
                // component for an identical profile.
                if *metadata.peek() != Some(p.clone()) {
                    metadata.set(Some(p));
                }
                if sparse {
                    profiles::queue_profile_request(pk);
                }
            }
            None => profiles::queue_profile_request(pk),
        }
    }));
    metadata
}
