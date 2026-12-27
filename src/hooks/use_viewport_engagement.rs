use crate::hooks::use_global_interaction::LARGE_INTERACTION_BATCH_SKIP;
use dioxus::prelude::*;
use nostr_sdk::prelude::EventId;
use std::collections::HashSet;
use crate::hooks::use_stale_guard::StaleGuard;

pub static ENGAGED_IDS: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);
/// Enqueue visible event anchors for the idle-deferred coalesced count
/// flush (3c-4) instead of bulk-fetching them directly.
///
/// The old `fetch_counts_for_visible` called
/// `fetch_interaction_counts_batch` with the shared 200/page × 300-total
/// burst bounds the moment cards scrolled into view — overlapping the
/// pagination flush (three concurrent `count_fetch` spans observed; a
/// 28-anchor viewport batch pulled 292 events and stalled the loop
/// 3.9s mid-scroll, and boot viewport batches held spans open 9.8s +
/// 5.1s beside the first-load stream). Enqueuing folds the visible set
/// into the SAME trailing-debounce flush: every scroll tick defers the
/// burst further, one coalesced, pagination-capped fetch fires when
/// scrolling pauses, and local-DB counts plus the live interaction
/// stream keep the cards painted in the meantime.
///
/// Ids are marked engaged regardless of the queue state below so the
/// viewport observer doesn't re-fire for the same visible set every
/// tick; a skipped/failed anchor is not retried here (same accepted
/// tradeoff as before — the global processor + live stream cover it).
///
/// The queue is a deduped FIFO `Vec` (R2 review): insertion order is
/// preserved so oldest-enqueued anchors flush first — see
/// `enqueue_count_anchors` in `routes/home/mod.rs`.
pub async fn enqueue_counts_for_visible(
    event_ids: Vec<String>,
    mut pending: Signal<Vec<EventId>>,
    flush_nonce: StaleGuard,
) {
    if event_ids.is_empty() {
        return;
    }
    let parsed: Vec<EventId> = event_ids
        .iter()
        .filter_map(|id| EventId::parse(id).ok())
        .collect();
    if parsed.is_empty() {
        return;
    }
    // v2 boot-stall plan: home-feed cards are covered by the engagement
    // live interaction stream — queueing a large visible set only defers a
    // boot parse+verify burst (see LARGE_INTERACTION_BATCH_SKIP). Check BEFORE
    // inserting into `ENGAGED_IDS` so skipped batches are not permanently
    // marked engaged without being queued.
    if parsed.len() >= LARGE_INTERACTION_BATCH_SKIP {
        log::info!(
            "Viewport engagement: {} visible events, skipping relay backfill (live stream covers)",
            parsed.len()
        );
        return;
    }
    const MAX_ENGAGED_IDS: usize = 10_000;
    {
        let mut engaged = ENGAGED_IDS.write();
        if engaged.len() >= MAX_ENGAGED_IDS {
            engaged.clear();
        }
        for id in &event_ids {
            engaged.insert(id.clone());
        }
    }
    let added = {
        let mut queue = pending.write();
        let before = queue.len();
        for id in parsed {
            if !queue.contains(&id) {
                queue.push(id);
            }
        }
        queue.len() > before
    };
    if added {
        // Re-arm the trailing debounce: the flush effect's newest spawn
        // owns the (now larger) coalesced round.
        flush_nonce.bump();
    }
}

pub fn clear_engaged() {
    ENGAGED_IDS.write().clear();
}

static NEXT_VIEWPORT_ENGAGEMENT_OBSERVER_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

const VIEWPORT_ENGAGEMENT_OBSERVER_JS: &str = r#"
(function() {
  const observerId = __OBSERVER_ID__;
  const containerId = __CONTAINER_ID__;
  window.__nbEngagementCleanups = window.__nbEngagementCleanups || {};
  window.__nbEngagementResets = window.__nbEngagementResets || {};
  if (typeof window.__nbEngagementCleanups[observerId] === 'function') {
    window.__nbEngagementCleanups[observerId]();
  }
  const seen = new Set();
  let pending = [];
  let flushTimer = null;
  let disposed = false;

  function flush() {
    flushTimer = null;
    if (disposed || pending.length === 0) return;
    const batch = pending;
    pending = [];
    dioxus.send(batch);
  }

  function queueId(id) {
    if (!id || seen.has(id)) return;
    seen.add(id);
    pending.push(id);
    if (pending.length >= 20) {
      if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
      flush();
    } else if (!flushTimer) {
      flushTimer = setTimeout(flush, 250);
    }
  }

  const io = typeof IntersectionObserver !== 'undefined'
    ? new IntersectionObserver((entries) => {
        if (disposed) return;
        for (const entry of entries) {
          if (entry.isIntersecting) {
            const id = entry.target.getAttribute('data-event-id');
            queueId(id);
            io.unobserve(entry.target);
          }
        }
      }, { rootMargin: '200px 0px' })
    : null;

  function observeElement(el) {
    if (!el || !io) return;
    const id = el.getAttribute && el.getAttribute('data-event-id');
    if (id && !seen.has(id)) {
      io.observe(el);
    }
  }

  function getRoot() {
    return (containerId && document.getElementById(containerId)) || document;
  }

  function scanExisting() {
    if (!io) return;
    const root = getRoot();
    if (!root || !root.querySelectorAll) return;
    const els = root.querySelectorAll('[data-event-id]');
    for (const el of els) {
      observeElement(el);
    }
  }

  const targetNode = (containerId && document.getElementById(containerId)) || document.body;
  const mo = typeof MutationObserver !== 'undefined' && targetNode
    ? new MutationObserver((mutations) => {
        if (disposed) return;
        for (const m of mutations) {
          for (const node of m.addedNodes) {
            if (node.nodeType !== 1) continue;
            if (node.hasAttribute && node.hasAttribute('data-event-id')) {
              observeElement(node);
            }
            if (node.querySelectorAll) {
              const nested = node.querySelectorAll('[data-event-id]');
              for (const child of nested) {
                observeElement(child);
              }
            }
          }
        }
      })
    : null;

  if (mo && targetNode) {
    mo.observe(targetNode, { childList: true, subtree: true });
  }
  scanExisting();

  window.__nbEngagementResets[observerId] = () => {
    if (disposed) return;
    seen.clear();
    pending = [];
    if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
    scanExisting();
  };

  return new Promise((resolve) => {
    window.__nbEngagementCleanups[observerId] = () => {
      if (disposed) return;
      disposed = true;
      if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
      if (io) io.disconnect();
      if (mo) mo.disconnect();
      delete window.__nbEngagementCleanups[observerId];
      delete window.__nbEngagementResets[observerId];
      resolve();
    };
  });
})();
"#;

/// Handle returned by [`use_viewport_engagement_observer`] for resetting DOM
/// seen-tracking when a feed switches tabs or epochs.
#[derive(Clone, Copy)]
pub struct ViewportEngagementHandle {
    observer_id: u64,
}

impl ViewportEngagementHandle {
    pub fn reset(&self) {
        let id = self.observer_id;
        let _ = document::eval(&format!(
            "if (window.__nbEngagementResets && typeof window.__nbEngagementResets[{id}] === 'function') {{ window.__nbEngagementResets[{id}](); }}"
        ));
    }
}

/// Reusable `IntersectionObserver` + `MutationObserver` viewport engagement
/// hook shared by Home and Profile feeds. Observes `[data-event-id]` cards
/// inside `container_id` (or `document` when `None`) and funnels newly visible
/// anchors into `pending` + `flush_nonce`.
pub fn use_viewport_engagement_observer(
    container_id: Option<String>,
    pending: Signal<Vec<EventId>>,
    flush_nonce: StaleGuard,
) -> ViewportEngagementHandle {
    let observer_id = use_hook(|| {
        NEXT_VIEWPORT_ENGAGEMENT_OBSERVER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    });
    let cid_js = match container_id.as_deref() {
        Some(id) => serde_json::to_string(id).unwrap_or_else(|_| "null".to_string()),
        None => "null".to_string(),
    };
    use_future(move || {
        let cid = cid_js.clone();
        async move {
            let script = VIEWPORT_ENGAGEMENT_OBSERVER_JS
                .replace("__OBSERVER_ID__", &observer_id.to_string())
                .replace("__CONTAINER_ID__", &cid);
            let mut eval = document::eval(&script);
            while let Ok(visible_ids) = eval.recv::<Vec<String>>().await {
                let unengaged: Vec<String> = {
                    let engaged = ENGAGED_IDS.peek();
                    visible_ids
                        .into_iter()
                        .filter(|id| !engaged.contains(id))
                        .collect()
                };
                if unengaged.is_empty() {
                    continue;
                }
                enqueue_counts_for_visible(unengaged, pending, flush_nonce).await;
            }
        }
    });
    use_drop(move || {
        let _ = document::eval(&format!(
            "if (window.__nbEngagementCleanups && typeof window.__nbEngagementCleanups[{observer_id}] === 'function') {{ window.__nbEngagementCleanups[{observer_id}](); }}"
        ));
    });
    ViewportEngagementHandle { observer_id }
}

/// Trailing-debounce coalesced count flush shared by Home and Profile feeds.
///
/// Waits 500 ms for scroll bursts to settle, drains at most `max_per_round`
/// anchors from `pending`, paints local DB counts first, then runs a single
/// bounded micro-batch relay fetch and merges into `INTERACTION_REGISTRY`.
pub fn spawn_coalesced_count_flush(
    nonce: u64,
    flush_nonce: StaleGuard,
    mut pending: Signal<Vec<EventId>>,
    max_per_round: usize,
) {
    if nonce == 0 || pending.peek().is_empty() {
        return;
    }
    let session_gen = crate::stores::auth_store::session_generation();
    spawn(async move {
        crate::platform::timer::sleep_ms(500).await;
        if flush_nonce.is_stale(nonce) || !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        let batch: Vec<EventId> = {
            let mut q = pending.write();
            let take_n = q.len().min(max_per_round);
            q.drain(..take_n).collect()
        };
        if batch.is_empty() {
            return;
        }
        let local = crate::services::aggregation::fetch_local_db_counts(&batch).await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        if !local.is_empty() {
            crate::hooks::merge_global_interactions_batch(&local);
        }
        if let Ok(remote) = crate::services::aggregation::fetch_interaction_counts_batch_micro(
            batch,
            std::time::Duration::from_secs(5),
        )
        .await
            && crate::stores::auth_store::session_current(session_gen)
            && !remote.is_empty()
        {
            crate::hooks::merge_global_interactions_batch(&remote);
        }
        if crate::stores::auth_store::session_current(session_gen)
            && !pending.peek().is_empty()
            && !flush_nonce.is_stale(nonce)
        {
            flush_nonce.bump();
        }
    });
}
