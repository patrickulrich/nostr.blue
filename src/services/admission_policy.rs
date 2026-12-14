//! Relay admission policy.
//!
//! Runs inside the SDK's relay connection tasks, i.e. on raw tokio threads
//! where Dioxus signals cannot be read (`Runtime::current()` is
//! thread-local). Everything it needs from the app's reactive state is
//! therefore mirrored into lock-guarded statics by [`refresh_relay_mirrors`],
//! which runs on the Dioxus runtime whenever the relay configuration changes.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, RwLock};
use nostr_sdk::error::Error as SdkError;
use nostr_sdk::policy::{AdmitPolicy, AdmitStatus};
use nostr_sdk::prelude::*;

/// Maximum accepted `content` length, in bytes.
const MAX_CONTENT_BYTES: usize = 100_000;
/// Maximum accepted number of tags.
const MAX_TAGS: usize = 1_000;
/// Maximum accepted size of the whole event (content plus tags), in bytes.
const MAX_SERIALIZED_BYTES: usize = 1024 * 1024;

/// The relays the client may authenticate to (NIP-42 AUTH).
///
/// AUTH discloses the user's pubkey to the relay, so it is answered only for
/// relays the user or the app itself chose: the app's default relays, the
/// app's indexer defaults (the directory service the user's own profile is
/// advertised through), and the relays in the user's own NIP-65, DM-inbox
/// and indexer lists. A relay the pool merely reached — through an event's
/// relay hint or the gossip engine — never receives an AUTH answer.
static AUTH_APPROVED_RELAYS: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Relays dynamically approved for NIP-42 AUTH during the current session
/// (e.g. joined NIP-29 group host relays or user-approved private relays).
static DYNAMIC_AUTH_APPROVED: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Mirror of the user's NIP-51 blocked relay list, consulted on connection.
static BLOCKED_RELAYS_MIRROR: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Canonical key for relay-set membership: the WHATWG URL normalization
/// (lowercased scheme and host), with the path-only trailing slash removed —
/// the SDK's `RelayUrl` keeps `wss://host/` and `wss://host` distinct, and
/// both spellings appear in relay lists. Falls back to a trimmed,
/// slash-stripped, lowercased form for unparsable values.
fn relay_key(url: &str) -> String {
    let normalized = url::Url::parse(url)
        .map(|parsed| parsed.to_string())
        .unwrap_or_else(|_| url.trim().to_string());
    normalized.trim_end_matches('/').to_string()
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether `relay_url` may receive an AUTH answer.
pub fn auth_approved(relay_url: &RelayUrl) -> bool {
    let key = relay_key(relay_url.as_str());
    if read(&BLOCKED_RELAYS_MIRROR).contains(&key) {
        return false;
    }
    read(&AUTH_APPROVED_RELAYS).contains(&key) || read(&DYNAMIC_AUTH_APPROVED).contains(&key)
}

/// Dynamically approve a relay URL for NIP-42 AUTH for the current session
/// (for example, a joined NIP-29 group relay). Blocked relays are never
/// authenticated to regardless.
pub fn approve_auth_relay(url: &str) {
    let key = relay_key(url);
    if !key.is_empty() {
        DYNAMIC_AUTH_APPROVED
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key);
    }
}

/// Clear all dynamically approved AUTH relays (logout/session reset).
pub fn clear_dynamic_auth_relays() {
    DYNAMIC_AUTH_APPROVED
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}

/// Whether `relay_url` is on the user's blocked list.
fn is_blocked(relay_url: &RelayUrl) -> bool {
    read(&BLOCKED_RELAYS_MIRROR).contains(&relay_key(relay_url.as_str()))
}

/// Rebuild the relay mirrors (approved-for-AUTH and blocked) from the current
/// relay configuration.
///
/// Reads Dioxus signals, so it must run on the Dioxus runtime. Called after
/// the user's relays are applied, after a pool reset, and at logout — the
/// approved set is the app defaults only while logged out.
pub fn refresh_relay_mirrors() {
    use dioxus::prelude::ReadableExt;

    let mut approved: HashSet<String> = crate::stores::relay::pool::DEFAULT_RELAYS
        .iter()
        .map(|url| relay_key(url))
        .collect();
    approved.extend(
        crate::stores::relay::nip65::DEFAULT_INDEXER_RELAYS
            .iter()
            .map(|url| relay_key(url)),
    );
    // Subscribing reads: inside [`spawn_relay_mirror_sync`] they register the
    // reactive context for every signal consulted here.
    let signed_in = *crate::stores::nostr_client::HAS_SIGNER.read();
    if signed_in {
        if let Some(metadata) = crate::stores::relay::nip65::USER_RELAY_METADATA.read().as_ref() {
            approved.extend(metadata.relays.iter().map(|relay| relay_key(&relay.url)));
            approved.extend(metadata.dm_relays.iter().map(|url| relay_key(url)));
        }
        approved.extend(
            crate::stores::relay::nip65::INDEXER_RELAYS
                .read()
                .iter()
                .map(|url| relay_key(url)),
        );
        // Kind 10013 private outbox relays (drafts, private storage),
        // Kind 10089 trusted relays, Kind 10012 favorite relays,
        // Kind 10007 search relays, and local user-configured relays.
        approved.extend(
            crate::stores::relay::nip65::OUTBOX_RELAYS
                .read()
                .iter()
                .map(|url| relay_key(url)),
        );
        approved.extend(
            crate::stores::relay::nip65::TRUSTED_RELAYS
                .read()
                .iter()
                .map(|url| relay_key(url)),
        );
        approved.extend(
            crate::stores::relay::nip65::FAVORITE_RELAYS
                .read()
                .iter()
                .map(|url| relay_key(url)),
        );
        approved.extend(
            crate::stores::relay::nip65::SEARCH_RELAYS
                .read()
                .iter()
                .map(|url| relay_key(url)),
        );
        approved.extend(
            crate::stores::relay::nip65::LOCAL_RELAYS
                .read()
                .iter()
                .map(|url| relay_key(url)),
        );
    }
    let blocked: HashSet<String> = crate::stores::relay::nip65::BLOCKED_RELAYS
        .read()
        .iter()
        .map(|url| relay_key(url))
        .collect();

    *AUTH_APPROVED_RELAYS.write().unwrap_or_else(|p| p.into_inner()) = approved;
    *BLOCKED_RELAYS_MIRROR.write().unwrap_or_else(|p| p.into_inner()) = blocked;
}

/// Keep the relay mirrors in sync with the reactive relay configuration for
/// the lifetime of the app: every change to the signed-in state, the user's
/// NIP-65 list, the indexer list or the blocked list rebuilds them. Started
/// once from the client initialization, on the Dioxus runtime.
pub fn spawn_relay_mirror_sync() {
    use dioxus::core::ReactiveContext;
    use std::sync::atomic::{AtomicBool, Ordering};

    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("relay_mirrors", async move {
        let (context, mut changes) = ReactiveContext::new();
        loop {
            // The refresh reads the relay signals, which subscribes this
            // context to them; any later change wakes the loop.
            context.reset_and_run_in(refresh_relay_mirrors);
            // `Err` means the context's sender is gone (app shutdown).
            if changes.recv().await.is_err() {
                break;
            }
        }
    });
}

/// Approximate serialized size without allocating: content plus every tag
/// item's length.
fn approximate_size(event: &Event) -> usize {
    event
        .tags
        .iter()
        .flat_map(|tag| tag.as_slice())
        .map(|item| item.len())
        .sum::<usize>()
        + event.content.len()
}

/// Custom admission policy for nostr.blue
///
/// Gates events by size, refuses connections to blocked relays, and answers
/// NIP-42 AUTH only for approved relays. Signature validity and NIP-40
/// expiry are already enforced by the SDK before `admit_event` runs; NIP-70
/// protected events are governed on the publish side only — reading them is
/// never refused.
#[derive(Debug, Default)]
pub struct NostrBlueAdmissionPolicy;

impl AdmitPolicy for NostrBlueAdmissionPolicy {
    fn admit_event<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
        _subscription_id: &'a SubscriptionId,
        event: &'a Event,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if event.content.len() > MAX_CONTENT_BYTES {
                log::warn!(
                    "Rejected oversized event {} from {} ({} bytes of content)",
                    event.id,
                    relay_url,
                    event.content.len()
                );
                return Ok(AdmitStatus::rejected("Event content too large"));
            }
            if event.tags.len() > MAX_TAGS {
                log::warn!(
                    "Rejected event {} from {} ({} tags)",
                    event.id,
                    relay_url,
                    event.tags.len()
                );
                return Ok(AdmitStatus::rejected("Event has too many tags"));
            }
            let size = approximate_size(event);
            if size > MAX_SERIALIZED_BYTES {
                log::warn!(
                    "Rejected oversized event {} from {} (~{} bytes)",
                    event.id,
                    relay_url,
                    size
                );
                return Ok(AdmitStatus::rejected("Event too large"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_relay<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if is_blocked(relay_url) {
                log::info!("Refused pool insertion for blocked relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            if !crate::stores::relay::coverage::is_connectable_relay_url(relay_url.as_str()) {
                log::debug!("Refused pool insertion for unconnectable relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay URL is not connectable"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_connection<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if is_blocked(relay_url) {
                log::info!("Refused connection to blocked relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_auth<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if auth_approved(relay_url) {
                Ok(AdmitStatus::success())
            } else {
                // Authenticating would disclose the user's pubkey to a relay
                // they did not choose.
                log::info!("Refused NIP-42 AUTH to unapproved relay {relay_url}");
                Ok(AdmitStatus::rejected("Relay is not approved for authentication"))
            }
        })
    }
}

#[cfg(test)]
pub(crate) fn seed_relays_for_tests(approved: &[&str], blocked: &[&str]) {
    *AUTH_APPROVED_RELAYS.write().unwrap() = approved.iter().map(|url| relay_key(url)).collect();
    DYNAMIC_AUTH_APPROVED.write().unwrap().clear();
    *BLOCKED_RELAYS_MIRROR.write().unwrap() = blocked.iter().map(|url| relay_key(url)).collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> NostrBlueAdmissionPolicy {
        NostrBlueAdmissionPolicy
    }

    fn url(value: &str) -> RelayUrl {
        RelayUrl::parse(value).unwrap()
    }

    fn event_with(content: &str, tags: usize) -> Event {
        use nostr::event::FinalizeEvent;
        let keys = nostr::key::Keys::generate();
        let tags: Vec<nostr::event::Tag> = (0..tags)
            .map(|i| nostr::event::Tag::parse(["t", &format!("tag-{i}")]).unwrap())
            .collect();
        nostr::event::EventBuilder::new(Kind::TextNote, content)
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn relay_key_normalises_trailing_slashes_and_case() {
        assert_eq!(relay_key("wss://relay.example/"), relay_key("wss://relay.example"));
        assert_eq!(relay_key("WSS://Relay.Example/"), relay_key("wss://relay.example"));
        assert_eq!(relay_key("not a url"), "not a url");
    }

    #[test]
    fn oversized_content_and_tags_are_rejected() {
        let policy = policy();
        let relay = url("wss://relay.example");
        let sub = SubscriptionId::new("test");

        let ok = event_with("hello", 3);
        assert_eq!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &ok)).unwrap(),
            AdmitStatus::Success
        );

        let big = event_with(&"x".repeat(MAX_CONTENT_BYTES + 1), 0);
        assert_ne!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &big)).unwrap(),
            AdmitStatus::Success
        );

        let many_tags = event_with("", MAX_TAGS + 1);
        assert_ne!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &many_tags)).unwrap(),
            AdmitStatus::Success
        );

        // Each tag item is ~10 bytes; a thousand tags stay far under the cap,
        // but content of MAX_CONTENT_BYTES with 1_000 large tags exceeds 1 MiB.
        let heavy = {
            use nostr::event::FinalizeEvent;
            let keys = nostr::key::Keys::generate();
            let tags: Vec<nostr::event::Tag> = (0..1_000)
                .map(|i| nostr::event::Tag::parse(["t", &format!("{i}-{}", "y".repeat(1_100))]).unwrap())
                .collect();
            nostr::event::EventBuilder::new(Kind::TextNote, "z".repeat(100_000))
                .tags(tags)
                .finalize(&keys)
                .unwrap()
        };
        assert!(approximate_size(&heavy) > MAX_SERIALIZED_BYTES);
        assert_ne!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &heavy)).unwrap(),
            AdmitStatus::Success
        );
    }

    #[test]
    fn protected_events_are_admitted_for_reading() {
        // NIP-70 governs publishing; a protected event from another user is
        // still displayed, never dropped on read.
        use nostr::event::FinalizeEvent;
        let keys = nostr::key::Keys::generate();
        let protected = nostr::event::EventBuilder::new(Kind::TextNote, "protected")
            .tags(vec![nostr::event::Tag::parse(["-"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        assert!(protected.is_protected());
        let relay = url("wss://relay.example");
        let sub = SubscriptionId::new("test");
        assert_eq!(
            futures::executor::block_on(policy().admit_event(&relay, &sub, &protected)).unwrap(),
            AdmitStatus::Success
        );
    }

    /// The two mirror tests seed process-wide statics: run them under one
    /// lock so the parallel test runner cannot interleave the seeds.
    fn mirror_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn auth_is_refused_for_relays_outside_the_approved_set() {
        let _lock = mirror_lock();
        seed_relays_for_tests(&["wss://default.example/"], &["wss://blocked.example"]);
        let policy = policy();

        assert!(auth_approved(&url("wss://default.example")));
        assert_eq!(
            futures::executor::block_on(policy.admit_auth(&url("wss://default.example"))).unwrap(),
            AdmitStatus::Success
        );
        // A relay reached through an event hint or gossip is not approved.
        assert!(!auth_approved(&url("wss://hint.example")));
        assert_ne!(
            futures::executor::block_on(policy.admit_auth(&url("wss://hint.example"))).unwrap(),
            AdmitStatus::Success
        );
    }

    #[test]
    fn connections_to_blocked_relays_are_refused() {
        let _lock = mirror_lock();
        seed_relays_for_tests(&[], &["wss://blocked.example/"]);
        let policy = policy();
        assert_ne!(
            futures::executor::block_on(policy.admit_connection(&url("wss://blocked.example")))
                .unwrap(),
            AdmitStatus::Success
        );
        assert_eq!(
            futures::executor::block_on(policy.admit_connection(&url("wss://other.example"))).unwrap(),
            AdmitStatus::Success
        );
    }
}
