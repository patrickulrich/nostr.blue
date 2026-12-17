//! View receipts, send-only: one gift-wrapped kind 1417 rumor per story
//! author, listing the story ids watched, sent when the viewer moves on
//! from that author's stories and when it closes. Off by default.
//!
//! The convention: the rumor has one `e` tag per story, one `p` tag for the
//! author and empty content; it is gift-wrapped (NIP-59) to the author only.
//! nostr.blue sends more than 30 ids as several messages, records ids as
//! sent only after a successful publish, and broadcasts the wrap from the
//! watching user's write relays (the publish queue cannot address the
//! author's inbox alone). nostr.blue does not receive or display receipts.

use crate::platform::future::{with_timeout_ms, BoxedFuture};
use crate::platform::spawn::spawn_forever_catch_unwind;
use dioxus::prelude::*;
use nostr::event::{EventBuilder, EventId, FinalizeUnsignedEvent, Kind, Tag, UnsignedEvent};
use nostr::key::PublicKey;
use std::collections::{BTreeMap, BTreeSet};

/// The shared receipt convention's rumor kind.
pub const RECEIPT_KIND: u16 = 1417;
/// Story ids per message; more are sent as several messages.
pub const IDS_PER_MESSAGE: usize = 30;
/// The sent list is bounded per account, oldest entries dropped first.
pub const MAX_SENT: usize = 800;
/// A batch that fails this many times is dropped.
pub const MAX_ATTEMPTS: u8 = 2;
/// A signer prompt not answered in this long fails the batch (it returns
/// to the pending list; no timer ever re-prompts).
pub const SIGNER_TIMEOUT_MS: u32 = 30_000;

fn pending_key(me: &str) -> String {
    format!("nostrblue_stories_view_receipts_pending_{me}")
}

fn sent_key(me: &str) -> String {
    format!("nostrblue_stories_view_receipts_sent_{me}")
}

/// The pending list as persisted, for one owning account.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Pending {
    /// Author hex → story ids watched and not yet reported.
    pub authors: BTreeMap<String, BTreeSet<String>>,
    /// Author hex → failed attempts so far.
    pub attempts: BTreeMap<String, u8>,
}

/// The account whose lists are in memory, then the lists.
static OWNER: GlobalSignal<Option<String>> = Signal::global(|| None);
static PENDING: GlobalSignal<Pending> = Signal::global(Pending::default);
static SENT: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Serializes sends: one batch in flight at a time.
static FLUSHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Batches dropped past the attempt cap, for the settings status line.
pub static DROPPED_BATCHES: GlobalSignal<u32> = Signal::global(|| 0);

// ── Pure helpers (unit-tested on values, not on the global signals) ──────

/// Whether a watched story earns a receipt: the setting is on, it is not
/// the user's own, and it has not been reported before.
pub fn should_note(setting_on: bool, story_author: &str, me: &str, already_sent: bool) -> bool {
    setting_on && story_author != me && !already_sent
}

/// Record ids as sent, bounded: the oldest entries go first.
pub fn push_sent(sent: &mut Vec<String>, ids: &[String]) {
    for id in ids {
        if !sent.contains(id) {
            sent.push(id.clone());
        }
    }
    if sent.len() > MAX_SENT {
        let drop = sent.len() - MAX_SENT;
        sent.drain(0..drop);
    }
}

/// Take ids out of the pending list — only `author`'s when given — before
/// any await: a crash mid-send leaves them in storage, so the next session
/// restores and retries the batch.
pub fn take_batch(pending: &mut Pending, author: Option<&str>) -> Vec<(String, Vec<String>)> {
    let keys: Vec<String> = match author {
        Some(a) => vec![a.to_string()],
        None => pending.authors.keys().cloned().collect(),
    };
    keys.into_iter()
        .filter_map(|a| {
            pending
                .authors
                .remove(&a)
                .map(|ids| (a, ids.into_iter().collect()))
        })
        .collect()
}

/// Return a failed batch to the pending list with its attempt counter, or
/// drop it past the cap. Returns `true` when dropped.
pub fn return_batch(pending: &mut Pending, author: &str, ids: &[String]) -> bool {
    let attempts = pending.attempts.entry(author.to_string()).or_insert(0);
    *attempts = attempts.saturating_add(1);
    if *attempts > MAX_ATTEMPTS {
        // Dropped: nothing stays pending for this author.
        pending.attempts.remove(author);
        pending.authors.remove(author);
        return true;
    }
    pending
        .authors
        .entry(author.to_string())
        .or_default()
        .extend(ids.iter().cloned());
    false
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The persisted lists are untrusted like everything else on disk: only
/// 64-hex ids and authors survive a load.
pub fn sanitize(pending: Pending, sent: Vec<String>) -> (Pending, Vec<String>) {
    let authors = pending
        .authors
        .into_iter()
        .filter(|(a, _)| is_hex64(a))
        .map(|(a, ids)| (a, ids.into_iter().filter(|i| is_hex64(i)).collect()))
        .collect();
    let attempts = pending
        .attempts
        .into_iter()
        .filter(|(a, _)| is_hex64(a))
        .collect();
    (
        Pending { authors, attempts },
        sent.into_iter().filter(|i| is_hex64(i)).collect(),
    )
}

/// The rumor for one message: one `e` tag per story id, the author's `p`
/// tag, empty content. `None` when no id parses or the author does not.
pub fn rumor(me: PublicKey, author: PublicKey, ids: &[String]) -> Option<UnsignedEvent> {
    let mut tags: Vec<Tag> = ids
        .iter()
        .filter_map(|id| EventId::parse(id).ok())
        .map(Tag::event)
        .collect();
    if tags.is_empty() {
        return None;
    }
    tags.push(Tag::public_key(author));
    Some(
        EventBuilder::new(Kind::Custom(RECEIPT_KIND), "")
            .tags(tags)
            .finalize_unsigned(me),
    )
}

/// Send one author's receipts, chunked, through `send` — the step that
/// wraps and enqueues (the real one signs; tests record).
pub async fn deliver_with<F>(
    me: PublicKey,
    author: PublicKey,
    ids: &[String],
    mut send: F,
) -> Result<(), String>
where
    F: FnMut(PublicKey, UnsignedEvent) -> BoxedFuture<'static, Result<(), String>>,
{
    for chunk in ids.chunks(IDS_PER_MESSAGE) {
        let rumor = rumor(me, author, chunk).ok_or("no valid story id in the batch")?;
        send(author, rumor).await?;
    }
    Ok(())
}

// ── Global glue ───────────────────────────────────────────────────────────

/// Load this account's lists from storage, once per account.
pub fn ensure_loaded(me: &str) {
    if OWNER.read().as_deref() == Some(me) {
        return;
    }
    let pending: Pending = crate::platform::storage::get_string(&pending_key(me))
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let sent: Vec<String> = crate::platform::storage::get_string(&sent_key(me))
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let (pending, sent) = sanitize(pending, sent);
    *PENDING.write() = pending;
    *SENT.write() = sent;
    *OWNER.write() = Some(me.to_string());
}

fn persist_pending(me: &str) {
    if let Ok(raw) = serde_json::to_string(&*PENDING.read())
        && let Err(e) = crate::platform::storage::set_string(&pending_key(me), &raw) {
            log::warn!("Stories: failed to persist pending receipts: {e}");
        }
}

fn persist_sent(me: &str) {
    if let Ok(raw) = serde_json::to_string(&*SENT.read())
        && let Err(e) = crate::platform::storage::set_string(&sent_key(me), &raw) {
            log::warn!("Stories: failed to persist sent receipts: {e}");
        }
}

/// Record a watched story for a receipt, when the setting is on. Nothing
/// happens for the user's own stories or for a story already reported.
pub fn note_viewed(story_author: &str, story_id: &str, me: &PublicKey) {
    let setting_on = crate::stores::ui::settings_store::SETTINGS.read().story_view_receipts;
    let me_hex = me.to_hex();
    if !should_note(setting_on, story_author, &me_hex, false) {
        return;
    }
    ensure_loaded(&me_hex);
    if SENT.read().iter().any(|s| s == story_id) {
        return;
    }
    PENDING
        .write()
        .authors
        .entry(story_author.to_string())
        .or_default()
        .insert(story_id.to_string());
    persist_pending(&me_hex);
}

/// Send pending receipts — only `author`'s when given, all when not — in
/// a store-owned task that survives the viewer unmounting. Retries ride on
/// the natural triggers (next author transition, close, next session).
pub fn flush(author: Option<&str>) {
    let author = author.map(str::to_string);
    spawn_forever_catch_unwind("story_view_receipts", async move {
        let _guard = FLUSHING.lock().await;
        let session_gen = super::session_generation();
        let Some(me_hex) = OWNER.read().clone() else {
            return;
        };
        // Batches recorded for another account are dropped, not signed.
        if crate::stores::auth_store::get_pubkey().as_deref() != Some(me_hex.as_str()) {
            return;
        }
        let Ok(me) = PublicKey::parse(&me_hex) else {
            return;
        };
        let Some(signer) = crate::stores::nostr_client::get_signer() else {
            return;
        };
        // Out of the list before anything can fail: a crash from here on
        // leaves the batch in storage for the next session to retry.
        let batch = take_batch(&mut PENDING.write(), author.as_deref());
        if batch.is_empty() {
            return;
        }
        let signer = signer.as_nostr_signer();
        for (author_hex, ids) in batch {
            if super::session_generation() != session_gen
                || crate::stores::auth_store::get_pubkey().as_deref() != Some(me_hex.as_str())
                || OWNER.peek().as_deref() != Some(me_hex.as_str())
            {
                return;
            }
            let Ok(author_pk) = PublicKey::parse(&author_hex) else {
                continue;
            };
            let outcome = deliver_with(me, author_pk, &ids, |author, rumor| {
                let signer = signer.clone();
                Box::pin(async move {
                    let wrap = with_timeout_ms(
                        crate::stores::signer::gift_wrap(&*signer, author, rumor),
                        SIGNER_TIMEOUT_MS,
                    )
                    .await??;
                    crate::stores::publish_queue::enqueue(
                        wrap,
                        crate::stores::publish_queue::types::QueueEventType::Other(
                            "story_view_receipt".to_string(),
                        ),
                        None,
                        std::collections::HashMap::new(),
                    )
                    .await;
                    Ok(())
                })
            })
            .await;
            if super::session_generation() != session_gen
                || crate::stores::auth_store::get_pubkey().as_deref() != Some(me_hex.as_str())
                || OWNER.peek().as_deref() != Some(me_hex.as_str())
            {
                return;
            }
            match outcome {
                Ok(()) => {
                    push_sent(&mut SENT.write(), &ids);
                    PENDING.write().attempts.remove(&author_hex);
                }
                Err(e) => {
                    let mut pending = PENDING.write();
                    if return_batch(&mut pending, &author_hex, &ids) {
                        log::warn!(
                            "Stories: view receipts for {author_hex} dropped after {MAX_ATTEMPTS} attempts: {e}"
                        );
                        *DROPPED_BATCHES.write() += 1;
                    } else {
                        log::info!("Stories: view receipts for {author_hex} deferred: {e}");
                    }
                }
            }
        }
        if super::session_generation() != session_gen
            || crate::stores::auth_store::get_pubkey().as_deref() != Some(me_hex.as_str())
            || OWNER.peek().as_deref() != Some(me_hex.as_str())
        {
            return;
        }
        persist_pending(&me_hex);
        persist_sent(&me_hex);
    });
}

/// Empty both lists for `me` (logout), and the count of the batches that
/// were dropped from them.
pub fn clear(me: &str) {
    super::bump_session_generation();
    *PENDING.write() = Pending::default();
    *SENT.write() = Vec::new();
    *OWNER.write() = None;
    *DROPPED_BATCHES.write() = 0;
    let _ = crate::platform::storage::delete(&pending_key(me));
    let _ = crate::platform::storage::delete(&sent_key(me));
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::Keys;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// `n` distinct 64-hex ids.
    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{i:0>4}{}", "a".repeat(60))).collect()
    }

    fn keys() -> (PublicKey, PublicKey) {
        (Keys::generate().public_key(), Keys::generate().public_key())
    }

    /// A `send` that records every rumor instead of signing.
    type Recorded = BoxedFuture<'static, Result<(), String>>;
    type RecordedSend = dyn FnMut(PublicKey, UnsignedEvent) -> Recorded;
    type SentLog = Rc<RefCell<Vec<(PublicKey, UnsignedEvent)>>>;
    fn recorder() -> (SentLog, Box<RecordedSend>) {
        let log: SentLog = Rc::new(RefCell::new(Vec::new()));
        let sink = log.clone();
        let send = move |author: PublicKey, rumor: UnsignedEvent| {
            sink.borrow_mut().push((author, rumor));
            Box::pin(async { Ok(()) }) as Recorded
        };
        (log, Box::new(send))
    }

    #[test]
    fn a_receipt_carries_one_e_tag_per_story_and_the_authors_p_tag() {
        let (me, author) = keys();
        let list = ids(3);
        let event = rumor(me, author, &list).unwrap();
        assert_eq!(event.kind, Kind::Custom(RECEIPT_KIND));
        assert_eq!(event.pubkey, me);
        assert!(event.content.is_empty());
        let e_tags: Vec<String> = event
            .tags
            .iter()
            .filter(|t| t.kind() == "e")
            .filter_map(|t| t.content().map(str::to_string))
            .collect();
        assert_eq!(e_tags, list);
        let p_tags: Vec<String> = event
            .tags
            .iter()
            .filter(|t| t.kind() == "p")
            .filter_map(|t| t.content().map(str::to_string))
            .collect();
        assert_eq!(p_tags, vec![author.to_hex()]);
        // Nothing valid: no rumor.
        assert!(rumor(me, author, &["not-an-id".to_string()]).is_none());
    }

    #[tokio::test]
    async fn more_than_thirty_ids_go_out_as_several_messages() {
        let (me, author) = keys();
        let (log, send) = recorder();
        let list = ids(31);
        deliver_with(me, author, &list, send).await.unwrap();
        // Scoped so the `Ref` is gone before the next await.
        {
            let sent = log.borrow();
            assert_eq!(sent.len(), 2);
            let counts: Vec<usize> = sent
                .iter()
                .map(|(_, r)| r.tags.iter().filter(|t| t.kind() == "e").count())
                .collect();
            assert_eq!(counts, vec![IDS_PER_MESSAGE, 1]);
            assert!(sent.iter().all(|(a, _)| *a == author));
        }

        let (log, send) = recorder();
        deliver_with(me, author, &ids(30), send).await.unwrap();
        assert_eq!(log.borrow().len(), 1);
    }

    #[test]
    fn one_batch_per_author_and_only_the_requested_author() {
        let mut pending = Pending::default();
        pending.authors.insert("a".repeat(64), ["1".to_string()].into_iter().collect());
        pending.authors.insert("b".repeat(64), ["2".to_string(), "3".to_string()].into_iter().collect());
        // Flush one author: its ids leave the list, the other stays.
        let batch = take_batch(&mut pending, Some(&"a".repeat(64)));
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].1, vec!["1".to_string()]);
        assert_eq!(pending.authors.len(), 1);
        assert!(pending.authors.contains_key(&"b".repeat(64)));
        // Flush all: everything leaves, before any await.
        let batch = take_batch(&mut pending, None);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].1.len(), 2);
        assert!(pending.authors.is_empty());
        assert!(take_batch(&mut pending, None).is_empty());
    }

    #[test]
    fn no_receipt_for_own_stories_when_off_or_when_already_sent() {
        let me = "me";
        assert!(should_note(true, "someone", me, false));
        assert!(!should_note(true, me, me, false), "own story");
        assert!(!should_note(false, "someone", me, false), "setting off");
        assert!(!should_note(true, "someone", me, true), "already sent");
    }

    #[test]
    fn sent_ids_are_recorded_once_and_capped_oldest_first() {
        let mut sent = Vec::new();
        push_sent(&mut sent, &["x".to_string(), "y".to_string()]);
        push_sent(&mut sent, &["y".to_string(), "z".to_string()]);
        assert_eq!(sent, vec!["x", "y", "z"]);
        let fresh = ids(MAX_SENT + 5);
        push_sent(&mut sent, &fresh);
        assert_eq!(sent.len(), MAX_SENT);
        assert!(!sent.contains(&"x".to_string()), "oldest dropped");
        assert_eq!(sent.last().map(String::as_str), fresh.last().map(String::as_str));
    }

    #[test]
    fn a_failed_batch_returns_until_the_cap_then_drops() {
        let mut pending = Pending::default();
        let author = "a".repeat(64);
        let list = vec!["1".to_string()];
        assert!(!return_batch(&mut pending, &author, &list), "attempt 1 returns");
        assert_eq!(pending.authors.get(&author).map(|s| s.len()), Some(1), "ids restored");
        assert!(!return_batch(&mut pending, &author, &list), "attempt 2 returns");
        assert_eq!(pending.attempts[&author], 2);
        assert!(return_batch(&mut pending, &author, &list), "attempt 3 drops");
        assert!(!pending.authors.contains_key(&author));
        assert!(!pending.attempts.contains_key(&author));
    }

    #[test]
    fn persisted_lists_are_sanitize_on_load() {
        let mut pending = Pending::default();
        pending.authors.insert("short".to_string(), ["1".to_string()].into_iter().collect());
        let good_author = "a".repeat(64);
        let good_id = "b".repeat(64);
        pending
            .authors
            .insert(good_author.to_string(), [good_id.to_string(), "bad".to_string()].into_iter().collect());
        let (pending, sent) = sanitize(pending, vec![good_id.to_string(), "nope".to_string()]);
        assert_eq!(pending.authors.len(), 1);
        assert_eq!(pending.authors[&good_author].len(), 1);
        assert!(pending.authors[&good_author].contains(&good_id));
        assert_eq!(sent, vec![good_id.to_string()]);
    }
}
