//! View receipts (send + receive): one gift-wrapped `kind 1417` rumor per
//! story author, listing the story IDs watched, sent when the viewer moves on
//! from that author's stories and when it closes. **Off by default**
//! (`AppSettings::story_view_receipts == false`).
//!
//! - Outgoing wraps target the story author's NIP-17 `kind 10050` inbox relays
//!   (falling back to their NIP-65 `kind 10002` read relays only when absent;
//!   skipped if neither is published — never broadcast to arbitrary public relays).
//! - Incoming wraps arrive via the shared `kind 1059` DM unwrap pump and are
//!   stored per-story (bounded to 400 stories / 72h TTL) so creators can view
//!   who opted in to send receipts on their own stories.

use nostrblue_protocol::CompactSortExt;
use crate::platform::future::{with_timeout_ms, BoxedFuture};
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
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
/// Maximum number of stories tracked in the incoming viewers cache.
pub const MAX_VIEWED_STORIES: usize = 400;
/// Maximum number of unique viewers stored per story (bounds memory & storage).
pub const MAX_VIEWERS_PER_STORY: usize = 500;
/// Incoming view receipts older than 72 hours are pruned.
pub const VIEW_RECEIPT_TTL_SECS: u64 = 72 * 60 * 60;
/// Maximum future clock skew tolerated on incoming view timestamps (5 min).
pub const MAX_FUTURE_SKEW_SECS: u64 = 300;

fn pending_key(me: &str) -> String {
    format!("nostrblue_stories_view_receipts_pending_{me}")
}

fn sent_key(me: &str) -> String {
    format!("nostrblue_stories_view_receipts_sent_{me}")
}

fn views_key(me: &str) -> String {
    format!("nostrblue_stories_views_{me}")
}

/// One incoming view receipt entry recorded on an own story.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoryViewerEntry {
    pub pubkey: String,
    pub viewed_at: u64,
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

/// Incoming story view receipts keyed by story event ID hex (bounded to 400 stories).
pub static STORY_VIEWS: GlobalEntityStore<String, Vec<StoryViewerEntry>> =
    Global::new(|| EntityMap::new(MAX_VIEWED_STORIES));

/// Monotonic revision counter bumped when incoming story views change.
pub static STORY_VIEWS_REVISION: GlobalSignal<u64> = Signal::global(|| 0);

/// Generation counter for debounced `STORY_VIEWS` persistence.
static VIEWS_PERSIST_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Pure validator for an incoming `kind 1417` view receipt rumor.
/// Returns `(story_ids, viewer_entry)` when valid, or `None` when spoofed,
/// self-sent, not addressed to `me_hex`, expired (>72h), or missing valid `e` tags.
pub fn validate_incoming_receipt(
    rumor: &UnsignedEvent,
    verified_sender: PublicKey,
    me_hex: &str,
    now_secs: u64,
) -> Option<(Vec<String>, StoryViewerEntry)> {
    if verified_sender != rumor.pubkey {
        return None;
    }
    if rumor.kind.as_u16() != RECEIPT_KIND {
        return None;
    }
    let sender_hex = verified_sender.to_hex();
    if sender_hex.eq_ignore_ascii_case(me_hex) {
        return None;
    }
    // Must carry a `p` tag matching `me_hex` (the story author).
    let addressed_to_me = rumor.tags.iter().any(|t| {
        t.kind() == "p"
            && t.content()
                .is_some_and(|p| p.eq_ignore_ascii_case(me_hex))
    });
    if !addressed_to_me {
        return None;
    }
    let raw_ts = rumor.created_at.as_secs();
    if now_secs.saturating_sub(raw_ts) > VIEW_RECEIPT_TTL_SECS {
        return None;
    }
    let clamped_ts = raw_ts.min(now_secs.saturating_add(MAX_FUTURE_SKEW_SECS));

    let mut story_ids = Vec::new();
    for tag in rumor.tags.iter() {
        if tag.kind() == "e"
            && let Some(raw_id) = tag.content()
            && is_hex64(raw_id)
        {
            let norm = raw_id.to_ascii_lowercase();
            if !story_ids.contains(&norm) {
                story_ids.push(norm);
                if story_ids.len() >= IDS_PER_MESSAGE {
                    break;
                }
            }
        }
    }
    if story_ids.is_empty() {
        return None;
    }
    Some((
        story_ids,
        StoryViewerEntry {
            pubkey: sender_hex,
            viewed_at: clamped_ts,
        },
    ))
}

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
    load_views_from_storage(me);
    *OWNER.write() = Some(me.to_string());
}

fn load_views_from_storage(me: &str) {
    let now = crate::platform::timestamp::now_secs();
    let raw = crate::platform::storage::get_string(&views_key(me));
    let Some(parsed) = raw
        .and_then(|s| serde_json::from_str::<BTreeMap<String, Vec<StoryViewerEntry>>>(&s).ok())
    else {
        return;
    };
    let store = STORY_VIEWS.resolve();
    let mut loaded_any = false;
    for (story_id, entries) in parsed.into_iter().take(MAX_VIEWED_STORIES) {
        if !is_hex64(&story_id) {
            continue;
        }
        let filtered: Vec<StoryViewerEntry> = entries
            .into_iter()
            .filter(|e| {
                is_hex64(&e.pubkey) && now.saturating_sub(e.viewed_at) <= VIEW_RECEIPT_TTL_SECS
            })
            .collect();
        if !filtered.is_empty() {
            store.insert_entry(story_id.to_ascii_lowercase(), filtered);
            loaded_any = true;
        }
    }
    if loaded_any {
        STORY_VIEWS_REVISION.with_mut(|r| *r = r.wrapping_add(1));
    }
}

fn persist_views(me: &str) {
    let now = crate::platform::timestamp::now_secs();
    let snap = STORY_VIEWS.resolve().snapshot_entries();
    let mut map: BTreeMap<String, Vec<StoryViewerEntry>> = BTreeMap::new();
    for (story_id, entries) in snap {
        let fresh: Vec<StoryViewerEntry> = entries
            .into_iter()
            .filter(|e| now.saturating_sub(e.viewed_at) <= VIEW_RECEIPT_TTL_SECS)
            .collect();
        if !fresh.is_empty() {
            map.insert(story_id, fresh);
        }
    }
    if let Ok(raw) = serde_json::to_string(&map) {
        let _ = crate::platform::storage::set_string(&views_key(me), &raw);
    }
}

fn is_own_story(story_id: &str, me_hex: &str) -> bool {
    let in_public = super::STORIES.peek().iter().any(|group| {
        group.author.eq_ignore_ascii_case(me_hex)
            && group
                .stories
                .iter()
                .any(|s| s.id.eq_ignore_ascii_case(story_id))
    });
    if in_public {
        return true;
    }
    crate::stores::close_friends_store::CLOSE_FRIENDS_STORIES
        .resolve()
        .peek_entry(story_id)
        .is_some_and(|s| s.author.eq_ignore_ascii_case(me_hex))
}

fn schedule_persist_views(me_hex: String) {
    let persist_gen = VIEWS_PERSIST_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let session_gen = super::session_generation();
    spawn_forever_catch_unwind("stories_views_persist", async move {
        crate::platform::timer::sleep_ms(2_000).await;
        if VIEWS_PERSIST_GEN.load(std::sync::atomic::Ordering::SeqCst) != persist_gen
            || super::session_generation() != session_gen
            || OWNER.peek().as_deref() != Some(me_hex.as_str())
        {
            return;
        }
        persist_views(&me_hex);
    });
}

/// Ingest an unwrapped `kind 1417` story view receipt arriving from the shared
/// NIP-59 DM gift-wrap stream.
pub fn ingest_unwrapped_receipt(unwrapped: &nostr::nips::nip59::UnwrappedGift) {
    let Some(me_hex) = crate::stores::auth_store::get_pubkey() else {
        return;
    };
    let sender_hex = unwrapped.sender.to_hex();
    if crate::stores::social::content_policy::is_author_blocked_cached(&sender_hex) {
        return;
    }
    ensure_loaded(&me_hex);
    let now = crate::platform::timestamp::now_secs();
    let Some((story_ids, entry)) =
        validate_incoming_receipt(&unwrapped.rumor, unwrapped.sender, &me_hex, now)
    else {
        return;
    };
    let store = STORY_VIEWS.resolve();
    let mut changed = false;
    for story_id in story_ids {
        // Only record view receipts for stories actually owned by the active user
        // (prevents unauthenticated stranger receipts from evicting real viewer logs).
        if !is_own_story(&story_id, &me_hex) {
            continue;
        }
        let mut viewers = store.peek_entry(&story_id).unwrap_or_default();
        let mut story_changed = false;
        if let Some(existing) = viewers
            .iter_mut()
            .find(|v| v.pubkey.eq_ignore_ascii_case(&entry.pubkey))
        {
            if entry.viewed_at > existing.viewed_at {
                existing.viewed_at = entry.viewed_at;
                story_changed = true;
            }
        } else if viewers.len() < MAX_VIEWERS_PER_STORY {
            viewers.push(entry.clone());
            viewers.sort_compact_by_key(|a| std::cmp::Reverse(a.viewed_at));
            story_changed = true;
        }
        if story_changed {
            store.insert_entry(story_id, viewers);
            changed = true;
        }
    }
    if changed {
        STORY_VIEWS_REVISION.with_mut(|r| *r = r.wrapping_add(1));
        schedule_persist_views(me_hex);
    }
}

/// Tracked lookup of incoming viewers for `story_id` (filters out blocked accounts).
pub fn viewers_for_story(story_id: &str) -> Vec<StoryViewerEntry> {
    if let Some(me) = crate::stores::auth_store::get_pubkey() {
        ensure_loaded(&me);
    }
    let _rev = *STORY_VIEWS_REVISION.read();
    STORY_VIEWS
        .resolve()
        .get_tracked(&story_id.to_ascii_lowercase())
        .unwrap_or_default()
        .into_iter()
        .filter(|v| !crate::stores::social::content_policy::is_author_blocked_cached(&v.pubkey))
        .collect()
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
        // Respect opt-out even for receipts that were queued before the user turned the setting off.
        if !crate::stores::ui::settings_store::SETTINGS
            .peek()
            .story_view_receipts
        {
            *PENDING.write() = Pending::default();
            persist_pending(&me_hex);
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
                || !crate::stores::ui::settings_store::SETTINGS
                    .peek()
                    .story_view_receipts
            {
                return;
            }
            let Ok(author_pk) = PublicKey::parse(&author_hex) else {
                continue;
            };
            let Some(client) = crate::stores::nostr_client::get_client() else {
                continue;
            };
            // Resolve the story author's NIP-17 inbox relays (or NIP-65 read relays
            // fallback). Never broadcast private view receipts to arbitrary write relays.
            let target_relays =
                crate::stores::dms::recipient_inbox_or_read_relays(&client, author_pk).await;
            if target_relays.is_empty() {
                log::info!(
                    "Stories: skipping view receipts for {author_hex} (no inbox or read relays published)"
                );
                continue;
            }
            let target_urls = crate::stores::dms::relay_urls(&target_relays);
            let outcome = deliver_with(me, author_pk, &ids, |author, rumor| {
                let signer = signer.clone();
                let urls = target_urls.clone();
                Box::pin(async move {
                    let wrap = with_timeout_ms(
                        crate::stores::signer::gift_wrap(&*signer, author, rumor),
                        SIGNER_TIMEOUT_MS,
                    )
                    .await??;
                    crate::stores::publish_queue::enqueue_targeted(
                        wrap,
                        crate::stores::publish_queue::types::QueueEventType::Other(
                            "story_view_receipt".to_string(),
                        ),
                        urls,
                        std::collections::HashMap::new(),
                    )
                    .await?;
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

/// Pure-memory reset for logout (`stories_store::reset` / `account_reset.rs`).
pub fn reset_memory() {
    VIEWS_PERSIST_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *PENDING.write() = Pending::default();
    *SENT.write() = Vec::new();
    *OWNER.write() = None;
    *DROPPED_BATCHES.write() = 0;
    STORY_VIEWS.resolve().clear_entries();
    *STORY_VIEWS_REVISION.write() = 0;
}

/// Empty both lists and incoming viewer records for `me` (logout).
pub fn clear(me: &str) {
    super::bump_session_generation();
    reset_memory();
    let _ = crate::platform::storage::delete(&pending_key(me));
    let _ = crate::platform::storage::delete(&sent_key(me));
    let _ = crate::platform::storage::delete(&views_key(me));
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

    #[test]
    fn incoming_receipt_validator_enforces_sender_recipient_ttl_and_cap() {
        let (viewer, me) = keys();
        let me_hex = me.to_hex();
        let now = 1_750_000_000u64;
        let many_ids = ids(IDS_PER_MESSAGE + 5);
        let mut r = rumor(viewer, me, &many_ids).unwrap();
        r.created_at = nostr::types::Timestamp::from_secs(now + 9_999);

        // Spoofed sender fails closed
        assert!(validate_incoming_receipt(&r, me, &me_hex, now).is_none());
        // Valid receipt clamps future timestamp and caps at IDS_PER_MESSAGE
        let (accepted_ids, entry) =
            validate_incoming_receipt(&r, viewer, &me_hex, now).expect("valid");
        assert_eq!(accepted_ids.len(), IDS_PER_MESSAGE);
        assert_eq!(entry.pubkey, viewer.to_hex());
        assert_eq!(entry.viewed_at, now + MAX_FUTURE_SKEW_SECS);

        // Stale (>72h) receipt is dropped
        r.created_at = nostr::types::Timestamp::from_secs(now - VIEW_RECEIPT_TTL_SECS - 1);
        assert!(validate_incoming_receipt(&r, viewer, &me_hex, now).is_none());

        // Self-sent receipt is ignored
        let self_r = rumor(me, me, &ids(1)).unwrap();
        assert!(validate_incoming_receipt(&self_r, me, &me_hex, now).is_none());

        // Receipt addressed to someone else is ignored
        let other = Keys::generate().public_key();
        let other_r = rumor(viewer, other, &ids(1)).unwrap();
        assert!(validate_incoming_receipt(&other_r, viewer, &me_hex, now).is_none());
    }
}
