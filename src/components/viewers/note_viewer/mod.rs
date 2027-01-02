use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::components::icons::{ArrowLeftIcon, SpinnerIcon};
use crate::components::{
    ClientInitializing, EditProposalCard, NoteCard, PublishQueueIndicator, ThreadedComment,
    VoiceMessageCard,
};
use crate::hooks::{use_mute_block_cache, use_relay_subscription};
use crate::routes::Route;
use crate::services::aggregation::{
    fetch_interaction_counts_batch_partitioned, fetch_local_db_counts,
    invalidate_interaction_counts_batch, merge_counts_batch_into, stream_interaction_counts_since,
    InteractionCounts, InteractionStreamHandle, StreamDeltaRecorder,
};
use crate::stores::back_navigation;
use crate::stores::nostr_client;
use crate::utils::nips::nip19::parse_event_id;
use crate::utils::{
    build_thread_tree, event::is_voice_message, filter_replies_to_descendants,
    resolve_thread_root_id, ThreadNode,
};
use crate::hooks::use_stale_guard::use_stale_guard;

mod loader;
mod replies;
mod thread;

use loader::*;
use replies::*;
use thread::*;

#[component]
pub fn NoteViewer(
    note_id: String,
    from_voice: Option<String>,
    #[props(default)] prefetched_event: Option<NostrEvent>,
) -> Element {
    let initial_is_voice = from_voice.as_ref().is_some_and(|v| v == "true");
    let mut note_data: Signal<Option<NostrEvent>> = use_signal(|| prefetched_event.clone());
    let mut parent_events = use_signal(Vec::<NostrEvent>::new);
    let mut replies = use_signal(Vec::<NostrEvent>::new);
    let mut loading = use_signal(|| true);
    let mut loading_replies = use_signal(|| false);
    let mut loading_earlier_parents = use_signal(|| false);
    let mut exhausted_parent_ids: Signal<HashSet<EventId>> = use_signal(HashSet::new);
    let mut reply_frontier: Signal<Vec<EventId>> = use_signal(Vec::new);
    let mut loading_deeper_replies = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut interaction_counts: Signal<HashMap<String, InteractionCounts>> =
        use_signal(HashMap::new);
    // R4 review: post-partition stream-delta ledger. The live stream
    // records every counter increment it applies for events created at/after
    // the partition `T`; when the counts batch's relay-truth rows later
    // REPLACE their painted rows (bounded `until = T-1`), the recorded
    // deltas are re-applied on top so streamed interactions survive the
    // replace instead of flickering away (see `merge_counts_batch_into`).
    // Non-reactive on purpose: nothing renders from it — it is written by
    // the stream task (an `Fn` recorder needs interior mutability) and
    // read once at batch-merge time.
    let stream_deltas: std::sync::Arc<
        std::sync::Mutex<HashMap<String, InteractionCounts>>,
    > = use_hook(|| std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())));
    let mut interaction_stream_handle: Signal<Option<InteractionStreamHandle>> =
        use_signal(|| None);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let load_generation = use_stale_guard();
    let mut reply_ids: Signal<HashSet<EventId>> = use_signal(HashSet::new);
    let mut collapsed_ids: Signal<HashSet<EventId>> = use_signal(HashSet::new);
    let mut collapse_non_followed = use_signal(|| false);

    // Memoized thread tree. The closure reads `note_data` and `replies`
    // signals inside its body, so Dioxus auto-subscribes the memo to both.
    // Returns `Vec::new()` until the active note is loaded. The `PartialEq`
    // short-circuit in `Memo::recompute` skips re-renders when the tree
    // didn't change.
    //
    // `filter_replies_to_descendants` performs a BFS from the active note's
    // id over the reply graph and returns only events that are descendants
    // of the active note. This compensates for the BFS reply fetch (which
    // over-fetches the entire thread root subtree) and the streaming root
    // subscription (which streams events for the whole thread). The tree
    // is now scoped to the active note's branch only.
    let thread_tree_memo = use_memo(move || -> Vec<ThreadNode> {
        let event_id = {
            let guard = note_data.read();
            match guard.as_ref() {
                Some(e) => e.id,
                None => return Vec::new(),
            }
        };
        let reply_vec = replies.read().clone();
        // Collect NIP-09 author-verified deletion targets (kind 5) from the
        // thread stream and exclude both deletion events themselves and any
        // reply deleted by its own author.
        let mut deleted_by_author: HashSet<(EventId, PublicKey)> = HashSet::new();
        for ev in &reply_vec {
            if ev.kind == Kind::EventDeletion {
                for target_id in ev.tags.event_ids() {
                    deleted_by_author.insert((target_id, ev.pubkey));
                }
            }
        }
        let non_deleted: Vec<NostrEvent> = reply_vec
            .into_iter()
            .filter(|ev| {
                ev.kind != Kind::EventDeletion
                    && !deleted_by_author.contains(&(ev.id, ev.pubkey))
            })
            .collect();
        let edit_kind = Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT);
        let filtered = filter_replies_to_descendants(non_deleted, event_id, &[edit_kind]);
        build_thread_tree(filtered, &event_id)
    });

    use_effect(use_reactive!(|note_id| {
        let note_id_str = note_id.clone();

        let this_generation = load_generation.bump();

        if let Some(handle) = interaction_stream_handle.write().take() {
            spawn(async move {
                handle.unsubscribe().await;
            });
        }

        // Seed from the prefetched event (if any) instead of blanking to a
        // spinner. The background fetch below still runs to refresh/confirm,
        // but the user sees content immediately when AddressViewer already
        // resolved the event.
        let initial_event = prefetched_event.clone();
        note_data.set(initial_event.clone());
        replies.set(Vec::new());
        parent_events.set(Vec::new());
        interaction_counts.set(HashMap::new());
        // New epoch = new partition: deltas recorded by the previous
        // thread-open's stream are stale (the new batch re-observes
        // everything below the new T). The recorder's generation gate
        // keeps a dying old stream from repopulating this after the clear.
        stream_deltas.lock().unwrap().clear();
        reply_ids.set(HashSet::new());
        exhausted_parent_ids.set(HashSet::new());
        loading_earlier_parents.set(false);
        reply_frontier.set(Vec::new());
        loading_deeper_replies.set(false);
        loading.set(initial_event.is_none());
        loading_replies.set(true);
        error.set(None);

        back_navigation::set_active_note_back_context(
            note_id_str.clone(),
            Vec::new(),
            initial_is_voice,
        );

        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            log::info!("Waiting for client initialization before loading note...");
            loading.set(false);
            loading_replies.set(false);
            return;
        }

        let event_id = match parse_event_id(&note_id_str) {
            Some(p) => p.event_id,
            None => match EventId::from_hex(&note_id_str) {
                Ok(id) => id,
                Err(e) => {
                    error.set(Some(format!("Invalid note ID: {}", e)));
                    loading.set(false);
                    loading_replies.set(false);
                    return;
                }
            },
        };

        crate::utils::thread_tree::invalidate_thread_tree_cache(&event_id);

        let replies_early = replies;
        let reply_ids_early = reply_ids;
        let lg = load_generation;
        let generation = this_generation;

        spawn(async move {
            if let Ok(db_replies) = fetch_replies_db(event_id).await {
                if lg.current() != generation { return; }
                let db_count = db_replies.len();
                merge_new_replies(db_replies, replies_early, reply_ids_early, event_id);
                log::info!("Phase 0: loaded {} replies from DB cache", db_count);
            }
        });

        // The spawned future below must be 'static, so anything it touches
        // is moved out of this FnMut closure — hand the delta ledger over
        // as a fresh Arc clone per epoch run (the original stays owned by
        // the closure).
        let deltas_for_spawn = std::sync::Arc::clone(&stream_deltas);
        spawn(async move {
            let note_result = fetch_main_note(&note_id_str).await;
            if load_generation.current() != this_generation {
                return;
            }

            let parent_ids = match &note_result {
                Ok(event) => {
                    note_data.set(Some(event.clone()));
                    back_navigation::set_active_note_back_context(
                        note_id_str.clone(),
                        Vec::new(),
                        is_voice_message(event),
                    );
                    loading.set(false);
                    let mut parent_ids = Vec::new();
                    if let Some(parent) =
                        crate::utils::thread_tree::get_parent_id(event)
                    {
                        parent_ids.push(parent);
                    }
                    if let Some(root) = crate::utils::thread_tree::resolve_thread_root_id(event)
                        && root != event.id && !parent_ids.contains(&root) {
                            parent_ids.push(root);
                        }
                    parent_ids
                }
                Err(e) => {
                    error.set(Some(e.clone()));
                    loading.set(false);
                    loading_replies.set(false);
                    return;
                }
            };

            let clicked_note = note_result.as_ref().unwrap().clone();
            let root_author = clicked_note.pubkey;

            let thread_root_id = resolve_thread_root_id(&clicked_note)
                .unwrap_or(clicked_note.id);

            let db_parents = fetch_parents_db(&parent_ids).await;
            if !db_parents.is_empty() {
                let mut sorted = db_parents;
                sorted.sort_compact_by_key(|a| a.created_at);
                parent_events.set(sorted);
            }

            let (parents_result, relay_replies_result, inbox_replies) = tokio::join!(
                fetch_parents_with_hints(parent_ids, &clicked_note, 8),
                fetch_replies_from_relays(event_id, Some(root_author)),
                fetch_replies_from_root_inbox(thread_root_id, &root_author)
            );

            if load_generation.current() != this_generation {
                return;
            }

            if let Ok(parent_fetch) = parents_result {
                let parents = parent_fetch.parents;
                let missing = parent_fetch.missing_ids;
                let mut merged: Vec<NostrEvent> = parent_events.peek().clone();
                for p in &parents {
                    if !merged.iter().any(|e| e.id == p.id) {
                        merged.push(p.clone());
                    }
                }
                merged.sort_compact_by_key(|a| a.created_at);
                back_navigation::set_active_note_back_context(
                    note_id_str.clone(),
                    merged.iter().map(|event| event.id.to_hex()).collect(),
                    note_data.peek().as_ref().is_some_and(is_voice_message),
                );
                parent_events.set(merged);

                if !missing.is_empty() {
                    let pe = parent_events;
                    let lg = load_generation;
                    let generation = this_generation;
                    let root_for_retry = thread_root_id;
                    spawn(async move {
                        retry_missing_parents(
                            missing,
                            root_for_retry,
                            lg,
                            generation,
                            pe,
                        )
                        .await;
                    });
                }
            }

            let (mut combined_replies, next_frontier) = match relay_replies_result {
                Ok(res) => (res.replies, res.next_frontier),
                Err(_) => (Vec::new(), Vec::new()),
            };
            reply_frontier.set(next_frontier);
            combined_replies.extend(inbox_replies);
            if !combined_replies.is_empty() {
                let relay_count = combined_replies.len();
                let reply_authors: HashSet<PublicKey> =
                    combined_replies.iter().map(|e| e.pubkey).collect();

                merge_new_replies(combined_replies, replies, reply_ids, event_id);
                log::info!(
                    "Phase 1: merged {} replies (total now {})",
                    relay_count,
                    replies.peek().len()
                );

                if !reply_authors.is_empty() {
                    let replies_bg = replies;
                    let lg = this_generation;
                    let load_gen = load_generation;
                    spawn(async move {
                        fetch_replies_phase2(
                            event_id,
                            reply_authors,
                            replies_bg,
                            reply_ids,
                            load_gen,
                            lg,
                        )
                        .await;
                    });
                }
            }

            loading_replies.set(false);

            use crate::utils::profile_prefetch;
            let mut all_events = Vec::new();
            if let Some(note) = note_data.peek().as_ref() {
                all_events.push(note.clone());
            }
            all_events.extend(parent_events.peek().iter().cloned());
            all_events.extend(replies.peek().iter().cloned());
            let sweep_authors = {
                let note = note_data.peek();
                let parents = parent_events.peek();
                let replies_snapshot = replies.peek();
                collect_thread_count_authors(
                    note.as_ref(),
                    &parents,
                    &replies_snapshot,
                    THREAD_COUNT_AUTHOR_CAP,
                )
            };
            let mut ic = interaction_counts;
            let mut ic_stream = interaction_stream_handle;
            let ids_for_counts: Vec<EventId> = all_events.iter().map(|e| e.id).collect();
            let ids_clone = ids_for_counts.clone();
            let ids_for_stream = ids_for_counts.clone();
            let lg_stream = this_generation;
            // `parent_events` is sorted ascending by `created_at`, so the
            // root leads; without parents the clicked note IS the root.
            let thread_root_id = parent_events
                .peek()
                .first()
                .map(|root| root.id)
                .or_else(|| note_data.peek().as_ref().map(|note| note.id));
            // R3 review: skip the full author-inbox sweep (and its L2 pop)
            // when this thread was swept recently — sweep events are
            // already persisted in the shared DB, so the local-DB paint +
            // the cache-served batch + the live stream cover the re-open.
            let skip_sweep = thread_root_id
                .is_some_and(thread_sweep_cooldown_active);
            if !ids_clone.is_empty() {
                spawn(async move {
                    // R3 review — time partition with the live stream: the
                    // stream (started below, independent of every backfill
                    // leg) owns events created at/after `partition`; the
                    // sweep and the counts batch are bounded strictly below
                    // it. Without the partition an interaction delivered by
                    // BOTH the sweep fetch and the stream subscription
                    // would be counted twice (+1 increment vs set-recount).
                    let partition = Timestamp::from(crate::platform::timestamp::now_secs());
                    let backfill_until = partition - 1u64;

                    // R4 review: delta-ledger recorder — generation-gated so
                    // an in-flight event from a dying previous-epoch stream
                    // cannot poison this epoch's ledger after the reset
                    // above (the counts map tolerates stale max-merges; the
                    // ledger does not). Cloned for the recorder; the merge
                    // site below locks `deltas_for_spawn` and holds the
                    // guard across the merge (R5 review).
                    let deltas_ledger = std::sync::Arc::clone(&deltas_for_spawn);
                    let ledger_gen = this_generation;
                    let ledger_load_gen = load_generation;
                    // Clippy: the recorder is !Send only because of the
                    // generation-peek Signal (UnsyncStorage); it lives on
                    // the single-threaded Dioxus runtime like every other
                    // signal-capturing closure here.
                    #[allow(clippy::arc_with_non_send_sync)]
                    let delta_ledger: StreamDeltaRecorder =
                        std::sync::Arc::new(move |anchor, delta| {
                            if ledger_load_gen.current() == ledger_gen {
                                deltas_ledger
                                    .lock()
                                    .unwrap()
                                    .entry(anchor.to_string())
                                    .or_default()
                                    .add_counters(&delta);
                            }
                        });

                    // Instant paint: whatever the local DB already holds.
                    // Merged (not `set`) because the stream started below
                    // may have applied increments before this lands.
                    let local_counts = fetch_local_db_counts(&ids_clone).await;
                    if !local_counts.is_empty() && load_generation.current() == this_generation {
                        let mut map = ic.write();
                        for (id, counts) in local_counts {
                            match map.get_mut(&id) {
                                Some(existing) => existing.merge_max(&counts),
                                None => {
                                    map.insert(id, counts);
                                }
                            }
                        }
                    }

                    // Live interaction stream FIRST (R3 review): it used to
                    // start only inside the batch's success branch, so a
                    // failed batch fetch killed the live stream entirely
                    // and the sweep + serial relay resolution blocked it.
                    // Starting it here (with the partition `since`) keeps
                    // live zaps/reactions flowing regardless of how the
                    // backfill legs fare. A generation change past this
                    // point unsubscribes before returning.
                    match stream_interaction_counts_since(
                        ids_for_stream,
                        ic,
                        Some(600),
                        Some(partition),
                        Some(delta_ledger),
                    )
                    .await
                    {
                        Ok(handle) => {
                            if load_generation.current() != lg_stream {
                                handle.unsubscribe().await;
                                return;
                            }
                            ic_stream.set(Some(handle));
                        }
                        Err(e) => {
                            log::warn!("Failed to start interaction stream: {}", e);
                            // Non-fatal: the batch + local DB still paint.
                        }
                    }

                    // Profile prefetch off the critical path: the sweep no
                    // longer waits on it (its kind-10002 side effect only
                    // fired for authors whose PROFILES were missing — the
                    // sweep now resolves relay lists explicitly and
                    // concurrently). Avatars are served by the per-card
                    // profile queue; this keeps the batched head start.
                    spawn(async move {
                        profile_prefetch::prefetch_event_authors(&all_events).await;
                    });

                    if !skip_sweep {
                        // Inbox sweep (see fetch_thread_interactions_from_author_inbox):
                        // reactions/reposts/zaps live on the thread authors'
                        // read relays, which the batch's ≤3-target pool leg
                        // cannot reach. The sweep drops them into the shared
                        // DB; the L2 pop below forces the batch to re-read it
                        // instead of serving pre-sweep zeros from cache.
                        fetch_thread_interactions_from_author_inbox(
                            &ids_clone,
                            &sweep_authors,
                            backfill_until,
                        )
                        .await;
                        if load_generation.current() != this_generation {
                            return;
                        }
                        invalidate_interaction_counts_batch(
                            &ids_clone.iter().map(|id| id.to_hex()).collect::<Vec<_>>(),
                        );
                    }

                    match fetch_interaction_counts_batch_partitioned(
                        ids_clone,
                        Duration::from_secs(5),
                        Some(backfill_until),
                    )
                    .await
                    {
                        Ok(batch) => {
                            if load_generation.current() != this_generation {
                                return;
                            }
                            // R3 review merge policy — see
                            // `merge_counts_batch_into`: relay-truth rows
                            // may correct counts DOWNWARD (deletions,
                            // un-likes); cache-served/truncated rows
                            // max-merge. R4: this epoch's stream deltas
                            // are re-applied on top of the relay-truth
                            // baselines so post-partition increments
                            // survive the replace.
                            //
                            // R5 review: hold the ledger lock across the
                            // snapshot AND the merge so the handover is
                            // atomic. Today both tasks run on Dioxus's
                            // single-threaded runtime (`Runtime::spawn`
                            // tasks are `Rc<LocalTask>` and the recorder
                            // is `!Send` by design) and there is no await
                            // between the two, so the window is
                            // unreachable — this guards a future `.await`
                            // insertion or a `Send`-recorder refactor.
                            // Lock order is one-way (ledger → counts
                            // signal): the stream records to the ledger
                            // BEFORE writing the signal and never holds
                            // both.
                            {
                                let ledger = deltas_for_spawn.lock().unwrap();
                                let mut map = ic.write();
                                merge_counts_batch_into(&mut map, batch, &ledger);
                            }
                        }
                        Err(e) => {
                            log::warn!("Interaction counts batch failed: {}", e);
                        }
                    }
                });
            }
        });
    }));

    {
        let note_id = note_data.read().as_ref().map(|e| e.id);
        let reply_since = crate::hooks::use_pinned_since(note_id);
        let reply_filter = note_id.map(|id| {
            Filter::new()
                .kinds(vec![
                    Kind::TextNote,
                    Kind::Comment,
                    Kind::VoiceMessageReply,
                    Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
                ])
                .event(id)
                .since(reply_since)
        });
        use_relay_subscription(reply_filter, move |event: &nostr::event::Event| {
            if reply_ids.write().insert(event.id) {
                log::info!(
                    "New reply received via streaming: {}",
                    event.id.to_hex()
                );
                replies.write().push(event.clone());
                if let Some(note) = note_data.peek().as_ref() {
                    crate::utils::thread_tree::invalidate_thread_tree_cache(&note.id);
                }
            }
        });
    }

    {
        let root_id_opt = note_data.read().as_ref().and_then(|event| {
            let root_id = resolve_thread_root_id(event)?;
            (root_id != event.id).then_some(root_id)
        });
        let root_since = crate::hooks::use_pinned_since(root_id_opt);
        let root_filter = root_id_opt.map(|root_id| {
            Filter::new()
                .kinds(vec![
                    Kind::TextNote,
                    Kind::Comment,
                    Kind::VoiceMessage,
                    Kind::VoiceMessageReply,
                ])
                .event(root_id)
                .since(root_since)
        });
        use_relay_subscription(root_filter, move |event: &nostr::event::Event| {
            if reply_ids.write().insert(event.id) {
                log::info!(
                    "Root subscription: new reply {}",
                    event.id.to_hex()
                );
                replies.write().push(event.clone());
                if let Some(note) = note_data.peek().as_ref() {
                    crate::utils::thread_tree::invalidate_thread_tree_cache(&note.id);
                }
            }
        });
    }

    // C1 — Deferred scroll application.
    //
    // `use_effect` runs after the DOM is committed, so by the time this
    // fires the real thread content is laid out (not the AddressViewer
    // spinner the Layout's scroll-to-zero hit). We subscribe to `note_data`
    // (via `.read()`) so this (re)fires whenever the main note becomes
    // available on each note_id change, and `peek` everything else to avoid
    // spurious subscriptions. Tasks spawned in an effect are NOT cancelled on
    // re-run, so the `load_generation` guard drops stale fires if the user
    // navigates to another note during the 16 ms settle window; all writes
    // are idempotent so coexistence is harmless. The `PENDING_SCROLL_TARGET`
    // (set by the Layout) is `Some(0.0)` for a forward push (open at top) and
    // `Some(saved_y)` for a Back navigation (restore prior position).
    use_effect(move || {
        let has_note = note_data.read().is_some();
        let generation = load_generation.current();
        if has_note {
            spawn(async move {
                // Yield one frame so DB-parent writes (set a few lines after
                // `note_data` in the main load effect) land before the reset.
                crate::platform::timer::sleep_ms(16).await;
                if load_generation.current() != generation {
                    return;
                }
                // Apply only when a target is actually pending. This effect
                // re-fires on EVERY `note_data` write — including the
                // prefetch→confirmed swap in the main load task, which
                // rewrites the same note shortly after the initial render.
                // By then the Layout's target has been consumed (None), and
                // an `unwrap_or(0.0)` fallback would yank a mid-read user
                // back to the top — reintroducing the #348 symptom on the
                // refresh path.
                let Some(target) = *crate::stores::ui::scroll_restore::PENDING_SCROLL_TARGET
                    .peek()
                else {
                    return;
                };
                crate::stores::ui::scroll_restore::set_scroll_y(target).await;
                *crate::stores::ui::scroll_restore::PENDING_SCROLL_TARGET.write() = None;
            });
        }
    });

    // C2a — Suppress browser scroll-anchoring during the initial load.
    //
    // When parent events prepend above the main note the browser's
    // `overflow-anchor` shifts the viewport to keep the main note in view —
    // the "thrown down" effect. Disabling anchoring on `<html>` makes the
    // explicit `scrollTo` above the sole authority on scroll position during
    // load. Re-keyed on `load_generation` so it re-disables on each
    // thread→thread navigation (same component, new note_id).
    use_effect(move || {
        let _gen = load_generation.track();
        spawn(async move {
            let _ = dioxus::document::eval(
                "document.documentElement.style.overflowAnchor = 'none'",
            )
            .await;
        });
    });

    // C2b — Restore scroll-anchoring once the initial load settles, so
    // streaming replies (appended within the visible area) still benefit from
    // the browser keeping the user's position stable.
    use_effect(move || {
        let replies_done = !*loading_replies.read();
        if replies_done {
            spawn(async move {
                let _ = dioxus::document::eval(
                    "document.documentElement.style.overflowAnchor = ''",
                )
                .await;
            });
        }
    });

    // Lazily fetch attestations for the viewed note so the reactive summary
    // badge inside `NoteCard` / `VoiceMessageCard` populates when real
    // attestations exist, without rendering an empty-state CTA bar.
    let viewed_assertion_ref = use_memo(move || {
        note_data
            .read()
            .as_ref()
            .map(nostrblue_protocol::attestations::assertion_ref_for_event)
    });
    let attestation_guard = use_stale_guard();
    use_effect(move || {
        let Some(target) = viewed_assertion_ref.read().clone() else {
            return;
        };
        let stamp = attestation_guard.bump();
        spawn(async move {
            let _ = crate::stores::social::attestation_store::fetch_attestations_for_ref(&target)
                .await;
            let _ = stamp;
        });
    });

    let note_id_for_drop = note_id.clone();
    use_drop(move || {
        back_navigation::clear_active_note_back_context(&note_id_for_drop);
        if let Some(handle) = interaction_stream_handle.write().take() {
            crate::platform::spawn::spawn_forever_catch_unwind("note_sub_cleanup", async move {
                handle.unsubscribe().await;
            });
        }
        // Safety net: if the user navigates away mid-load (before
        // `loading_replies` settles), restore scroll-anchoring. `spawn_forever`
        // (not `spawn`) so the eval survives this scope's teardown.
        dioxus::core::spawn_forever(async move {
            let _ = dioxus::document::eval(
                "document.documentElement.style.overflowAnchor = ''",
            )
            .await;
        });
    });

    rsx! {
        div { class: "min-h-screen",
            {
                let data_is_voice = note_data.read().as_ref().map(is_voice_message);
                let is_voice_note = data_is_voice.unwrap_or(initial_is_voice);
                let back_route = if is_voice_note {
                    Route::VoiceMessages {}
                } else {
                    Route::Home {
                        list: String::new(),
                    }
                };
                let title = if is_voice_note {
                    "Voice Message"
                } else {
                    "Post"
                };
                let nav = use_navigator();
                let fallback_route = back_route.clone();
                rsx! {
                    div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                        div { class: "min-h-[52px] px-3 sm:px-4 py-2 flex items-center justify-between gap-3",
                            div { class: "flex items-center gap-2.5 min-w-0",
                                button {
                                    r#type: "button",
                                    aria_label: "Go back",
                                    class: "p-1.5 -ml-1 hover:bg-accent rounded-full transition text-muted-foreground hover:text-foreground shrink-0 cursor-pointer",
                                    onclick: move |_| {
                                        if nav.can_go_back() {
                                            nav.go_back();
                                        } else {
                                            nav.push(fallback_route.clone());
                                        }
                                    },
                                    ArrowLeftIcon { class: "w-5 h-5".to_string() }
                                }
                                h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate", "{title}" }
                            }
                            div { class: "lg:hidden shrink-0",
                                PublishQueueIndicator {}
                            }
                        }
                    }
                }
            }
            if !*nostr_client::CLIENT_INITIALIZED.read()
                || (*loading.read() && note_data.read().is_none())
            {
                ClientInitializing {}
            } else if let Some(err) = error.read().as_ref() {
                div { class: "p-6",
                    div { class: "p-4 bg-destructive/10 text-destructive rounded-xl border border-destructive/25 text-sm",
                        "{err}"
                    }
                }
            } else if let Some(event) = note_data.read().as_ref() {
                {
                    let parents_snapshot = parent_events.read();
                    let oldest_node = parents_snapshot.first().unwrap_or(event);
                    let next_unloaded_parent =
                        crate::utils::thread_tree::get_parent_id(oldest_node).filter(|pid| {
                            *pid != event.id
                                && !parents_snapshot.iter().any(|p| p.id == *pid)
                                && !exhausted_parent_ids.read().contains(pid)
                        });
                    let anchor_for_load = oldest_node.clone();
                    drop(parents_snapshot);
                    if let Some(target_pid) = next_unloaded_parent {
                        let is_loading_more = *loading_earlier_parents.read();
                        let note_id_for_back = note_id.clone();
                        rsx! {
                            div { class: "px-4 py-2 border-b border-border bg-muted/20 flex items-center justify-center",
                                button {
                                    r#type: "button",
                                    disabled: is_loading_more,
                                    class: "inline-flex items-center gap-2 px-3 py-1.5 rounded-full text-xs font-medium text-primary hover:bg-accent border border-border transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| {
                                        if *loading_earlier_parents.peek() {
                                            return;
                                        }
                                        loading_earlier_parents.set(true);
                                        let anchor = anchor_for_load.clone();
                                        let load_gen = load_generation.current();
                                        let back_id = note_id_for_back.clone();
                                        spawn(async move {
                                            let res = fetch_parents_with_hints(
                                                vec![target_pid],
                                                &anchor,
                                                8,
                                            )
                                            .await;
                                            if load_generation.current() != load_gen {
                                                return;
                                            }
                                            match res {
                                                Ok(pf) if !pf.parents.is_empty() => {
                                                    let new_ids: Vec<EventId> =
                                                        pf.parents.iter().map(|p| p.id).collect();
                                                    let mut merged = parent_events.peek().clone();
                                                    let before = merged.len();
                                                    for p in pf.parents {
                                                        if !merged.iter().any(|e| e.id == p.id) {
                                                            merged.push(p);
                                                        }
                                                    }
                                                    if merged.len() == before {
                                                        exhausted_parent_ids.write().insert(target_pid);
                                                    } else {
                                                        merged.sort_compact_by_key(|a| a.created_at);
                                                        back_navigation::set_active_note_back_context(
                                                            back_id,
                                                            merged.iter().map(|e| e.id.to_hex()).collect(),
                                                            note_data.peek().as_ref().is_some_and(is_voice_message),
                                                        );
                                                        parent_events.set(merged);
                                                        if !new_ids.is_empty()
                                                            && let Ok(batch) =
                                                                fetch_interaction_counts_batch_partitioned(
                                                                    new_ids,
                                                                    Duration::from_secs(5),
                                                                    None,
                                                                )
                                                                .await
                                                            && load_generation.current() == load_gen
                                                        {
                                                            let mut map = interaction_counts.write();
                                                            for (id, c) in batch.counts {
                                                                map.entry(id)
                                                                    .and_modify(|e| e.merge_max(&c))
                                                                    .or_insert(c);
                                                            }
                                                        }
                                                    }
                                                }
                                                _ => {
                                                    exhausted_parent_ids.write().insert(target_pid);
                                                }
                                            }
                                            if load_generation.current() == load_gen {
                                                loading_earlier_parents.set(false);
                                            }
                                        });
                                    },
                                    if is_loading_more {
                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                        "Loading earlier parents…"
                                    } else {
                                        "Load earlier parent"
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                if !parent_events.read().is_empty() {
                    div { class: "border-b-2 border-blue-500/20",
                        for parent in parent_events.read().iter() {
                            div { key: "{parent.id}", class: "relative",
                                if is_voice_message(parent) {
                                    VoiceMessageCard {
                                        event: parent.clone(),
                                    }
                                } else {
                                    NoteCard {
                                        event: parent.clone(),
                                         precomputed_counts: interaction_counts.read().get(&parent.id.to_hex()).cloned(),
                                         collapsible: true,
                                         cached_muted_posts: cached_muted_posts.read().clone(),
                                         cached_blocked_users: cached_blocked_users.read().clone(),
                                         cached_muted_words: cached_muted_words.read().clone(),
                                     }
                                 }
                                 div { class: "absolute left-[40px] top-[60px] bottom-0 w-0.5 bg-border" }
                            }
                        }
                    }
                }
                if is_voice_message(event) {
                    for _ in std::iter::once(()) {
                        VoiceMessageCard {
                            key: "{event.id}",
                            event: event.clone(),
                        }
                    }
                } else {
                    for _ in std::iter::once(()) {
                        {
                            let root_event_id = event.id;
                            rsx! {
                                NoteCard {
                                    key: "{event.id}",
                                    event: event.clone(),
                                    root_event: Some(event.clone()),
                                     precomputed_counts: interaction_counts.read().get(&event.id.to_hex()).cloned(),
                                     collapsible: false,
                                     cached_muted_posts: cached_muted_posts.read().clone(),
                                     cached_blocked_users: cached_blocked_users.read().clone(),
                                     cached_muted_words: cached_muted_words.read().clone(),
                                     on_reply: move |reply_event: NostrEvent| {
                                        if reply_ids.write().insert(reply_event.id) {
                                            log::info!("Adding reply optimistically from main note: {}", reply_event.id.to_hex());
                                            replies.write().push(reply_event);
                                            crate::utils::thread_tree::invalidate_thread_tree_cache(&root_event_id);
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
                div { class: "border-b border-border" }
                if *loading_replies.read() && parent_events.read().is_empty() && replies.read().is_empty() {
                    div { class: "flex items-center justify-center py-10",
                        div { class: "flex flex-col items-center gap-2.5 text-center",
                            div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center text-primary",
                                SpinnerIcon { class: "w-5 h-5 animate-spin".to_string() }
                            }
                            p { class: "text-sm text-muted-foreground", "Loading replies..." }
                        }
                    }
                } else {{
                    // Read the memoized tree. `.cloned()` subscribes the current
                    // render to the memo's signal and returns an owned Vec. The
                    // memo handles the parent-chain filter, the sibling filter,
                    // the edit-kind filter, and the tree build.
                    let thread_tree: Vec<ThreadNode> = thread_tree_memo.cloned();
                    // Proposals are cheap to partition (O(n) linear scan), so we
                    // compute them inline rather than extending the memo's
                    // return type. (Memo would also need its return type to be
                    // `PartialEq`, which `Vec<NostrEvent>` is not.)
                    let edit_kind = Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT);
                    let proposals: Vec<NostrEvent> = replies
                        .read()
                        .iter()
                        .filter(|e| e.kind == edit_kind && e.pubkey != event.pubkey)
                        .cloned()
                        .collect();
                    let root_event_id = event.id;
                    let root_author_pk = event.pubkey;
                    let original_for_proposals = event.clone();
                    let has_content = !thread_tree.is_empty() || !proposals.is_empty();
                    let thread_tree_for_toggle = thread_tree.clone();
                    if !has_content && !*loading_replies.read() {
                        rsx! {
                            div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                                p { "No replies yet" }
                                p { class: "text-sm", "Be the first to reply!" }
                            }
                        }
                    } else {
                        rsx! {
                            if !thread_tree.is_empty() {
                                div { class: "flex items-center justify-between px-4 py-2 border-b border-border bg-muted/20 text-xs text-muted-foreground",
                                    span { class: "font-medium",
                                        if thread_tree.len() == 1 {
                                            "1 reply branch"
                                        } else {
                                            "{thread_tree.len()} reply branches"
                                        }
                                    }
                                    div { class: "flex items-center gap-2",
                                        if !collapsed_ids.read().is_empty() {
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-1 rounded hover:bg-accent text-foreground transition",
                                                onclick: move |_| {
                                                    collapsed_ids.write().clear();
                                                    collapse_non_followed.set(false);
                                                },
                                                "Expand all"
                                            }
                                        }
                                        if crate::stores::auth_store::is_authenticated() {
                                            button {
                                                r#type: "button",
                                                class: if *collapse_non_followed.read() {
                                                    "px-2 py-1 rounded bg-primary/15 text-primary font-medium transition"
                                                } else {
                                                    "px-2 py-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground transition"
                                                },
                                                onclick: move |_| {
                                                    let next = !*collapse_non_followed.peek();
                                                    collapse_non_followed.set(next);
                                                    let mut set = collapsed_ids.write();
                                                    set.clear();
                                                    if next {
                                                        let my_pk = crate::stores::auth_store::get_pubkey().unwrap_or_default();
                                                        fn collect_unfollowed(
                                                            nodes: &[ThreadNode],
                                                            root_author: PublicKey,
                                                            my_pk: &str,
                                                            out: &mut HashSet<EventId>,
                                                        ) {
                                                            for n in nodes {
                                                                let pk_hex = n.event.pubkey.to_hex();
                                                                let keep = n.event.pubkey == root_author
                                                                    || pk_hex == my_pk
                                                                    || nostr_client::is_following_cached(&pk_hex)
                                                                    || crate::stores::social::wot_store::is_known_or_trusted(&pk_hex);
                                                                if !keep {
                                                                    out.insert(n.event.id);
                                                                } else {
                                                                    collect_unfollowed(&n.children, root_author, my_pk, out);
                                                                }
                                                            }
                                                        }
                                                        collect_unfollowed(&thread_tree_for_toggle, root_author_pk, &my_pk, &mut set);
                                                    }
                                                },
                                                if *collapse_non_followed.read() {
                                                    "Showing Web of Trust"
                                                } else {
                                                    "Collapse out-of-network"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "divide-y divide-border",
                                for proposal in proposals {
                                    EditProposalCard {
                                        key: "{proposal.id}",
                                        event: proposal,
                                        original_event: original_for_proposals.clone(),
                                    }
                                }
                                for node in thread_tree {
                                    ThreadedComment {
                                        key: "{node.event.id}",
                                        node: node.clone(),
                                        depth: 0,
                                        root_event: Some(event.clone()),
                                         precomputed_counts: interaction_counts.read().get(&node.event.id.to_hex()).cloned(),
                                         counts_map: Some(interaction_counts),
                                         cached_muted_posts: cached_muted_posts.read().clone(),
                                         cached_blocked_users: cached_blocked_users.read().clone(),
                                         cached_muted_words: cached_muted_words.read().clone(),
                                         collapsed_ids: Some(collapsed_ids),
                                         parent_created_at: Some(event.created_at.as_secs()),
                                         on_reply: move |reply_event: NostrEvent| {
                                            if reply_ids.write().insert(reply_event.id) {
                                                log::info!("Adding reply optimistically: {}", reply_event.id.to_hex());
                                                replies.write().push(reply_event);
                                                crate::utils::thread_tree::invalidate_thread_tree_cache(&root_event_id);
                                            }
                                        },
                                    }
                                }
                            }
                            if !reply_frontier.read().is_empty() && !*loading_replies.read() {
                                div { class: "py-4 flex items-center justify-center",
                                    button {
                                        r#type: "button",
                                        disabled: *loading_deeper_replies.read(),
                                        class: "inline-flex items-center gap-2 px-4 py-2 rounded-full text-xs font-medium text-primary hover:bg-accent border border-border transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| {
                                            if *loading_deeper_replies.peek() {
                                                return;
                                            }
                                            let frontier = reply_frontier.peek().clone();
                                            if frontier.is_empty() {
                                                return;
                                            }
                                            loading_deeper_replies.set(true);
                                            let seen = reply_ids.peek().clone();
                                            let load_gen = load_generation.current();
                                            spawn(async move {
                                                match fetch_deeper_replies_bfs(frontier, seen, 3).await {
                                                    Ok(res) => {
                                                        if load_generation.current() != load_gen {
                                                            return;
                                                        }
                                                        let new_ids: Vec<EventId> =
                                                            res.replies.iter().map(|e| e.id).collect();
                                                        let new_events = res.replies.clone();
                                                        reply_frontier.set(res.next_frontier);
                                                        merge_new_replies(
                                                            res.replies,
                                                            replies,
                                                            reply_ids,
                                                            root_event_id,
                                                        );
                                                        if !new_events.is_empty() {
                                                            spawn(async move {
                                                                crate::utils::profile_prefetch::prefetch_event_authors(&new_events).await;
                                                            });
                                                        }
                                                        if !new_ids.is_empty()
                                                            && let Ok(batch) =
                                                                fetch_interaction_counts_batch_partitioned(
                                                                    new_ids,
                                                                    Duration::from_secs(5),
                                                                    None,
                                                                )
                                                                .await
                                                            && load_generation.current() == load_gen
                                                        {
                                                            let mut map = interaction_counts.write();
                                                            for (id, c) in batch.counts {
                                                                map.entry(id)
                                                                    .and_modify(|e| e.merge_max(&c))
                                                                    .or_insert(c);
                                                            }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        log::warn!("Load deeper replies failed: {}", e);
                                                        if load_generation.current() == load_gen {
                                                            reply_frontier.set(Vec::new());
                                                        }
                                                    }
                                                }
                                                if load_generation.current() == load_gen {
                                                    loading_deeper_replies.set(false);
                                                }
                                            });
                                        },
                                        if *loading_deeper_replies.read() {
                                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                            "Loading deeper replies…"
                                        } else {
                                            "Load deeper replies"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    fn note_by(pubkey: &Keys, created_at: u64) -> NostrEvent {
        EventBuilder::new(Kind::TextNote, "test")
            .custom_created_at(Timestamp::from(created_at))
            .finalize(pubkey)
            .unwrap()
    }

    /// Parent-chain authors lead (ascending `created_at` order puts the
    /// thread root first), the clicked note's author comes next, reply
    /// authors last. The clicked note's author is not duplicated.
    #[test]
    fn collect_thread_count_authors_prioritizes_root_chain() {
        let root_author = Keys::generate();
        let mid_author = Keys::generate();
        let clicked_author = Keys::generate();
        let reply_author = Keys::generate();

        let root = note_by(&root_author, 1_000);
        let mid = note_by(&mid_author, 1_100);
        let clicked = note_by(&clicked_author, 1_200);
        let reply = note_by(&reply_author, 1_300);

        let authors = collect_thread_count_authors(
            Some(&clicked),
            &[mid, root], // unsorted input: dedup/order comes from call-site sort
            &[reply],
            THREAD_COUNT_AUTHOR_CAP,
        );

        assert_eq!(
            authors,
            vec![
                mid_author.public_key(),
                root_author.public_key(),
                clicked_author.public_key(),
                reply_author.public_key(),
            ]
        );
    }

    /// With no parents the clicked note IS the root: its author leads.
    #[test]
    fn collect_thread_count_authors_clicked_first_when_no_parents() {
        let clicked_author = Keys::generate();
        let reply_author = Keys::generate();
        let clicked = note_by(&clicked_author, 1_000);
        let reply = note_by(&reply_author, 1_100);

        let authors = collect_thread_count_authors(
            Some(&clicked),
            &[],
            &[reply],
            THREAD_COUNT_AUTHOR_CAP,
        );

        assert_eq!(
            authors,
            vec![clicked_author.public_key(), reply_author.public_key()]
        );
    }

    /// Duplicate authors across the chain/replies collapse to one entry.
    #[test]
    fn collect_thread_count_authors_dedups() {
        let author = Keys::generate();
        let other = Keys::generate();
        let root = note_by(&author, 1_000);
        let clicked = note_by(&author, 1_100);
        let reply = note_by(&other, 1_200);
        let own_reply = note_by(&author, 1_300);

        let authors = collect_thread_count_authors(
            Some(&clicked),
            &[root],
            &[reply, own_reply],
            THREAD_COUNT_AUTHOR_CAP,
        );

        assert_eq!(authors, vec![author.public_key(), other.public_key()]);
    }

    /// The author list is capped so the sweep's kind 10002 resolutions
    /// stay bounded; the cap keeps insertion (priority) order.
    #[test]
    fn collect_thread_count_authors_caps_in_priority_order() {
        let keys: Vec<Keys> = (0..4).map(|_| Keys::generate()).collect();
        let clicked = note_by(&keys[0], 1_000);
        let parents: Vec<NostrEvent> = keys[1..]
            .iter()
            .enumerate()
            .map(|(i, k)| note_by(k, 1_100 + i as u64))
            .collect();

        let authors = collect_thread_count_authors(Some(&clicked), &parents, &[], 3);

        // parents first (keys[1], keys[2], keys[3]), then clicked — capped at 3.
        assert_eq!(
            authors,
            vec![keys[1].public_key(), keys[2].public_key(), keys[3].public_key()]
        );
    }
}
