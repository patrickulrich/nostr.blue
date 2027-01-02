/**
 * Vertical video stage controller for `/videos/verts`.
 *
 * Consolidates 60 fps progress bar compositing, GPU touch-drag & pinch physics,
 * synchronous mobile autoplay activation, 250 ms stale-playback recovery,
 * loop-completion & WebVTT cue tracking, editable-focus & tab visibility
 * observation, Web Cache API lookahead prefetching, diagnostic HTTP probing,
 * and Media Session bridging behind a single Dioxus `document::Eval` channel.
 */
(function () {
  if (window.vertsStage && window.vertsStage.__version === 1) {
    return;
  }

  const PREFETCH_CACHE_NAME = 'nostr-blue-verts-prefetch-v1';
  const MAX_WEB_CACHE_BYTES = 48 * 1024 * 1024;
  const MAX_WEB_CACHE_ENTRIES = 12;
  const MAX_MEM_FALLBACK_BYTES = 16 * 1024 * 1024;
  const MAX_MEM_FALLBACK_ENTRIES = 2;
  const MAX_AUTH_BLOB_BYTES = 32 * 1024 * 1024;
  const STALL_IDLE_ABORT_MS = 8000;
  const PER_CLIP_TIMEOUT_MS = 20000;
  const STALE_INTERVAL_MS = 250;
  const STALE_GRACE_TICKS = 5; // 1.25s post-play grace
  const STALE_FREEZE_TICKS = 8; // 2.0s frozen position threshold
  const STALE_MAX_KICKS = 2;
  const HOLD_PEEK_MS = 200;
  const PINCH_THRESHOLD_PX = 64;
  const CAPTION_GAP_BRIDGE_MS = 300;
  const NO_SWIPE_SELECTOR =
    '[data-verts-no-swipe], button, a, input, textarea, select, [role="dialog"], [role="menu"], [contenteditable="true"]';
  const EDITABLE_SELECTOR =
    'input, textarea, select, [contenteditable="true"], [role="textbox"]';

  const instances = new Map();
  const nonCorsOrigins = new Set();
  const memFallbackBlobs = new Map(); // url -> { blob, size, lastUsed }
  let memFallbackBytes = 0;

  function reducedMotion() {
    try {
      return Boolean(
        window.matchMedia &&
          window.matchMedia('(prefers-reduced-motion: reduce)').matches
      );
    } catch (_) {
      return false;
    }
  }

  function originOf(url) {
    try {
      return new URL(url, window.location.href).origin;
    } catch (_) {
      return '';
    }
  }

  function isEditableEl(el) {
    if (!el || el.nodeType !== 1) return false;
    try {
      if (el.isContentEditable) return true;
      return Boolean(el.matches && el.matches(EDITABLE_SELECTOR));
    } catch (_) {
      const tag = (el.tagName || '').toUpperCase();
      return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
    }
  }

  function isNoSwipeTarget(target) {
    if (!target || target.nodeType !== 1) return false;
    try {
      return Boolean(target.closest && target.closest(NO_SWIPE_SELECTOR));
    } catch (_) {
      return false;
    }
  }

  function touchDistance(t0, t1) {
    const dx = t1.clientX - t0.clientX;
    const dy = t1.clientY - t0.clientY;
    return Math.hypot(dx, dy);
  }

  function formatTimecode(secs) {
    const s = Math.max(0, Math.floor(Number.isFinite(secs) ? secs : 0));
    const m = Math.floor(s / 60);
    const r = s % 60;
    return m + ':' + (r < 10 ? '0' : '') + r;
  }

  async function openPrefetchCache() {
    if (typeof caches === 'undefined' || !caches || !caches.open) {
      return null;
    }
    try {
      return await caches.open(PREFETCH_CACHE_NAME);
    } catch (_) {
      return null;
    }
  }

  async function readCacheEntrySize(resp) {
    if (!resp) return 0;
    const hdr = resp.headers && resp.headers.get('X-NB-Size');
    if (hdr) {
      const n = parseInt(hdr, 10);
      if (Number.isFinite(n) && n > 0) return n;
    }
    const cl = resp.headers && resp.headers.get('Content-Length');
    if (cl) {
      const n = parseInt(cl, 10);
      if (Number.isFinite(n) && n > 0) return n;
    }
    return 0;
  }

  async function pruneWebCache(maxBytes, maxEntries) {
    const cache = await openPrefetchCache();
    if (!cache) {
      while (
        memFallbackBlobs.size > Math.min(maxEntries, MAX_MEM_FALLBACK_ENTRIES) ||
        memFallbackBytes > Math.min(maxBytes, MAX_MEM_FALLBACK_BYTES)
      ) {
        let oldestKey = null;
        let oldestTs = Infinity;
        for (const [k, v] of memFallbackBlobs.entries()) {
          if (v.lastUsed < oldestTs) {
            oldestTs = v.lastUsed;
            oldestKey = k;
          }
        }
        if (!oldestKey) break;
        const entry = memFallbackBlobs.get(oldestKey);
        memFallbackBlobs.delete(oldestKey);
        memFallbackBytes = Math.max(0, memFallbackBytes - (entry ? entry.size : 0));
      }
      return;
    }
    try {
      const keys = await cache.keys();
      const entries = [];
      let totalBytes = 0;
      for (const req of keys) {
        const resp = await cache.match(req);
        const size = await readCacheEntrySize(resp);
        const tsHdr = resp && resp.headers ? resp.headers.get('X-NB-Ts') : null;
        const ts = tsHdr ? parseInt(tsHdr, 10) || 0 : 0;
        totalBytes += size;
        entries.push({ req, size, ts });
      }
      entries.sort((a, b) => a.ts - b.ts);
      while (
        entries.length > 0 &&
        (entries.length > maxEntries || totalBytes > maxBytes)
      ) {
        const victim = entries.shift();
        await cache.delete(victim.req);
        totalBytes = Math.max(0, totalBytes - victim.size);
      }
    } catch (_) {}
  }

  async function storePrefetchedBlob(url, blob, contentType) {
    const size = blob.size || 0;
    const cache = await openPrefetchCache();
    if (!cache) {
      if (size > MAX_MEM_FALLBACK_BYTES) return false;
      const existing = memFallbackBlobs.get(url);
      if (existing) {
        memFallbackBytes = Math.max(0, memFallbackBytes - existing.size);
        memFallbackBlobs.delete(url);
      }
      memFallbackBlobs.set(url, { blob, size, lastUsed: Date.now() });
      memFallbackBytes += size;
      await pruneWebCache(MAX_MEM_FALLBACK_BYTES, MAX_MEM_FALLBACK_ENTRIES);
      return true;
    }
    try {
      if (navigator.storage && typeof navigator.storage.estimate === 'function') {
        const est = await navigator.storage.estimate();
        if (est && est.quota && est.usage && est.usage + size > est.quota * 0.9) {
          await pruneWebCache(Math.floor(MAX_WEB_CACHE_BYTES / 2), 4);
        }
      }
      await pruneWebCache(
        Math.max(0, MAX_WEB_CACHE_BYTES - size),
        Math.max(1, MAX_WEB_CACHE_ENTRIES - 1)
      );
      const headers = new Headers();
      if (contentType) headers.set('Content-Type', contentType);
      headers.set('X-NB-Size', String(size));
      headers.set('X-NB-Ts', String(Date.now()));
      await cache.put(url, new Response(blob, { status: 200, headers }));
      return true;
    } catch (_) {
      return false;
    }
  }

  async function getCachedBlob(url) {
    const mem = memFallbackBlobs.get(url);
    if (mem) {
      mem.lastUsed = Date.now();
      return mem.blob;
    }
    const cache = await openPrefetchCache();
    if (!cache) return null;
    try {
      const resp = await cache.match(url);
      if (!resp || !resp.ok) return null;
      return await resp.blob();
    } catch (_) {
      return null;
    }
  }

  async function hasCachedUrl(url) {
    if (memFallbackBlobs.has(url)) return true;
    const cache = await openPrefetchCache();
    if (!cache) return false;
    try {
      const resp = await cache.match(url);
      return Boolean(resp && resp.ok);
    } catch (_) {
      return false;
    }
  }

  async function clearAllPrefetchCaches() {
    memFallbackBlobs.clear();
    memFallbackBytes = 0;
    if (typeof caches !== 'undefined' && caches && caches.delete) {
      try {
        await caches.delete(PREFETCH_CACHE_NAME);
      } catch (_) {}
    }
  }

  function createController(instanceId, containerId, emit) {
    const state = {
      id: instanceId,
      containerId,
      emit,
      disposed: false,
      activeDomId: '',
      nextDomId: '',
      prevDomId: '',
      atTop: true,
      atBottom: false,
      modalOpen: false,
      userPaused: false,
      hiddenPausedByUs: false,
      peekActive: false,
      peekPausedByUs: false,
      // Stale playback watchdog
      staleTimer: null,
      staleGraceLeft: STALE_GRACE_TICKS,
      staleFrozenTicks: 0,
      staleKickCount: 0,
      lastCheckedTime: -1,
      // Loop & caption tracking
      lastLoopTime: 0,
      cuesByDomId: new Map(), // domId -> [{ start, end, text }]
      lastCaptionText: '',
      lastCaptionEndMs: 0,
      // Progress rAF compositor
      rafId: null,
      scrubbing: false,
      // Touch & gesture state
      touchTracking: false,
      touchStartY: 0,
      touchStartX: 0,
      touchStartMs: 0,
      dragY: 0,
      rawDragY: 0,
      isVerticalDrag: false,
      holdTimer: null,
      pinchStartDist: 0,
      pinchTriggered: false,
      // Slot activation generation guards
      slotGen: new Map(), // domId -> monotonic number
      activeGen: 0,
      // Web prefetch state
      prefetchQueue: [],
      prefetchAbort: null,
      prefetchInFlightUrl: null,
      prefetchInFlightBytes: 0,
      prefetchLoopGen: 0,
      prefetchLoopActive: false,
      prefetchPaused: false,
      prefetchMaxClipBytes: 12 * 1024 * 1024,
      prefetchCooldowns: new Map(), // url -> untilMs
      slotObjectUrls: new Map(), // remoteUrl -> blobUrl (<= 2 live)
      authObjectUrls: new Map(), // domId -> blobUrl
      authAbortControllers: new Map(), // domId -> AbortController
      // Bound DOM listener cleanup
      cleanups: [],
      activeVideoListeners: null,
    };

    function safeEmit(payload) {
      if (state.disposed) return;
      try {
        state.emit(payload);
      } catch (_) {}
    }

    function getContainer() {
      return document.getElementById(state.containerId);
    }

    function getVideo(domId) {
      if (!domId) return null;
      return document.getElementById(domId);
    }

    function updateProgressDom(currentTime, duration) {
      const container = getContainer();
      if (!container) return;
      const fill = container.querySelector('[data-verts-progress-fill]');
      const dur = Number.isFinite(duration) && duration > 0 ? duration : 0;
      const cur = Number.isFinite(currentTime) && currentTime >= 0 ? currentTime : 0;
      const ratio = dur > 0 ? Math.max(0, Math.min(1, cur / dur)) : 0;
      if (fill) {
        fill.style.transform = 'scaleX(' + ratio.toFixed(4) + ')';
      }
      const timeLabel = container.querySelector('[data-verts-timecode]');
      if (timeLabel && !state.scrubbing) {
        timeLabel.textContent = formatTimecode(cur) + ' / ' + formatTimecode(dur);
      }
    }

    function updateCaptionCue(domId, currentTime) {
      const cues = state.cuesByDomId.get(domId);
      if (!cues || cues.length === 0) {
        if (state.lastCaptionText !== '') {
          state.lastCaptionText = '';
          safeEmit({ type: 'caption_cue', domId, text: '' });
        }
        return;
      }
      const nowMs = Date.now();
      let matched = '';
      for (let i = 0; i < cues.length; i++) {
        const c = cues[i];
        if (currentTime >= c.start && currentTime <= c.end) {
          matched = c.text;
          state.lastCaptionEndMs = nowMs;
          break;
        }
      }
      if (matched !== '') {
        if (matched !== state.lastCaptionText) {
          state.lastCaptionText = matched;
          safeEmit({ type: 'caption_cue', domId, text: matched });
        }
      } else if (
        state.lastCaptionText !== '' &&
        nowMs - state.lastCaptionEndMs >= CAPTION_GAP_BRIDGE_MS
      ) {
        state.lastCaptionText = '';
        safeEmit({ type: 'caption_cue', domId, text: '' });
      }
    }

    function stopProgressRaf() {
      if (state.rafId !== null) {
        cancelAnimationFrame(state.rafId);
        state.rafId = null;
      }
    }

    function startProgressRaf() {
      if (state.disposed || state.rafId !== null || reducedMotion()) return;
      const tick = () => {
        state.rafId = null;
        if (state.disposed) return;
        const el = getVideo(state.activeDomId);
        if (!el || el.paused || el.ended) return;
        const dur = Number.isFinite(el.duration) ? el.duration : 0;
        const cur = Number.isFinite(el.currentTime) ? el.currentTime : 0;
        if (!state.scrubbing) {
          updateProgressDom(cur, dur);
        }
        updateCaptionCue(state.activeDomId, cur);
        state.rafId = requestAnimationFrame(tick);
      };
      state.rafId = requestAnimationFrame(tick);
    }

    function resetStaleWatchdog() {
      state.staleGraceLeft = STALE_GRACE_TICKS;
      state.staleFrozenTicks = 0;
      state.staleKickCount = 0;
      state.lastCheckedTime = -1;
    }

    function startStaleWatchdog() {
      if (state.staleTimer !== null) return;
      state.staleTimer = setInterval(() => {
        if (state.disposed || document.hidden || state.modalOpen || state.peekActive) {
          return;
        }
        const el = getVideo(state.activeDomId);
        if (!el || el.paused || el.ended || el.readyState < 2) {
          state.staleFrozenTicks = 0;
          return;
        }
        const cur = Number.isFinite(el.currentTime) ? el.currentTime : 0;
        if (state.staleGraceLeft > 0) {
          state.staleGraceLeft -= 1;
          state.lastCheckedTime = cur;
          return;
        }
        if (Math.abs(cur - state.lastCheckedTime) < 0.005) {
          state.staleFrozenTicks += 1;
          if (state.staleFrozenTicks >= STALE_FREEZE_TICKS) {
            state.staleFrozenTicks = 0;
            if (state.staleKickCount < STALE_MAX_KICKS) {
              state.staleKickCount += 1;
              try {
                const dur = Number.isFinite(el.duration) ? el.duration : 0;
                const target = dur > 0 ? Math.min(dur - 0.05, cur + 0.04) : cur + 0.04;
                el.currentTime = Math.max(0, target);
                const p = el.play();
                if (p && typeof p.catch === 'function') p.catch(() => {});
              } catch (_) {}
              state.staleGraceLeft = 3;
            } else {
              const failedDom = state.activeDomId;
              resetStaleWatchdog();
              safeEmit({ type: 'stale_failover', domId: failedDom });
            }
          }
        } else {
          state.staleFrozenTicks = 0;
          state.staleKickCount = 0;
          state.lastCheckedTime = cur;
        }
      }, STALE_INTERVAL_MS);
    }

    function detachActiveVideoListeners() {
      if (state.activeVideoListeners) {
        state.activeVideoListeners();
        state.activeVideoListeners = null;
      }
      stopProgressRaf();
    }

    function bindActiveVideoListeners(domId) {
      detachActiveVideoListeners();
      const el = getVideo(domId);
      if (!el) return;
      state.lastLoopTime = Number.isFinite(el.currentTime) ? el.currentTime : 0;
      resetStaleWatchdog();

      const onPlay = () => {
        resetStaleWatchdog();
        startProgressRaf();
      };
      const onPause = () => {
        stopProgressRaf();
      };
      const onLoadedMetadata = () => {
        const dur = Number.isFinite(el.duration) ? el.duration : 0;
        updateProgressDom(el.currentTime || 0, dur);
        safeEmit({
          type: 'metadata',
          domId,
          width: el.videoWidth || 0,
          height: el.videoHeight || 0,
          duration: dur,
        });
      };
      const onTimeUpdate = () => {
        const dur = Number.isFinite(el.duration) ? el.duration : 0;
        const cur = Number.isFinite(el.currentTime) ? el.currentTime : 0;
        if (dur >= 1.5 && state.lastLoopTime >= dur - 1.0 && cur <= 1.0) {
          safeEmit({ type: 'loop_completed', domId });
        }
        state.lastLoopTime = cur;
        if (!state.scrubbing) {
          updateProgressDom(cur, dur);
        }
        updateCaptionCue(domId, cur);
      };

      el.addEventListener('playing', onPlay);
      el.addEventListener('pause', onPause);
      el.addEventListener('loadedmetadata', onLoadedMetadata);
      el.addEventListener('timeupdate', onTimeUpdate);
      if (el.readyState >= 1) {
        onLoadedMetadata();
      }
      if (!el.paused && !el.ended) {
        startProgressRaf();
      }

      state.activeVideoListeners = () => {
        el.removeEventListener('playing', onPlay);
        el.removeEventListener('pause', onPause);
        el.removeEventListener('loadedmetadata', onLoadedMetadata);
        el.removeEventListener('timeupdate', onTimeUpdate);
      };
    }

    function applySlotTransforms(dyPx, animate) {
      const container = getContainer();
      if (!container) return;
      const slots = container.querySelectorAll('[data-verts-slot]');
      for (let i = 0; i < slots.length; i++) {
        const slot = slots[i];
        const rel = parseInt(slot.getAttribute('data-rel-offset') || '0', 10) || 0;
        if (!animate || reducedMotion()) {
          slot.style.transition = 'none';
        } else {
          slot.style.transition = 'transform 200ms cubic-bezier(0.22, 1, 0.36, 1)';
        }
        if (dyPx === 0) {
          slot.style.transform = 'translate3d(0, ' + rel * 100 + '%, 0)';
        } else {
          slot.style.transform =
            'translate3d(0, calc(' + rel * 100 + '% + ' + dyPx.toFixed(1) + 'px), 0)';
        }
      }
    }

    function clearHoldTimer() {
      if (state.holdTimer !== null) {
        clearTimeout(state.holdTimer);
        state.holdTimer = null;
      }
    }

    function endHoldPeek() {
      clearHoldTimer();
      if (!state.peekActive) return;
      state.peekActive = false;
      if (state.peekPausedByUs) {
        state.peekPausedByUs = false;
        const el = getVideo(state.activeDomId);
        if (el && el.paused && !state.userPaused && !state.modalOpen) {
          try {
            const p = el.play();
            if (p && typeof p.catch === 'function') p.catch(() => {});
          } catch (_) {}
        }
      }
      safeEmit({ type: 'peek_change', active: false });
    }

    function trySyncPlayDom(domId, muted) {
      const el = getVideo(domId);
      if (!el || state.disposed) return;
      try {
        el.muted = Boolean(muted);
        const p = el.play();
        if (p && typeof p.catch === 'function') {
          p.catch((err) => {
            if (state.disposed) return;
            if (err && err.name === 'NotAllowedError' && !el.muted) {
              el.muted = true;
              try {
                const p2 = el.play();
                if (p2 && typeof p2.catch === 'function') p2.catch(() => {});
              } catch (_) {}
              safeEmit({ type: 'play_outcome', domId, outcome: 'muted-autoplay' });
            }
          });
        }
      } catch (_) {}
    }

    async function configureSlot(cmd) {
      const domId = cmd.domId;
      if (!domId || state.disposed) return;

      const mySlotGen = (state.slotGen.get(domId) || 0) + 1;
      state.slotGen.set(domId, mySlotGen);
      let myActiveGen = state.activeGen;
      if (cmd.isActive) {
        myActiveGen = ++state.activeGen;
        state.activeDomId = domId;
        state.userPaused = false;
        bindActiveVideoListeners(domId);
      } else if (state.activeDomId === domId) {
        state.activeGen += 1;
        state.activeDomId = '';
        detachActiveVideoListeners();
      }

      const isStale = () =>
        state.disposed ||
        state.slotGen.get(domId) !== mySlotGen ||
        (cmd.isActive &&
          (state.activeGen !== myActiveGen || state.activeDomId !== domId));

      const el = getVideo(domId);
      if (!el) {
        if (cmd.isActive) {
          // Wait one animation frame in case Dioxus just committed the `<video>`.
          await new Promise((r) => requestAnimationFrame(r));
          if (isStale()) return;
        }
      }
      const video = getVideo(domId);
      if (!video || isStale()) return;
      if (cmd.isActive) {
        bindActiveVideoListeners(domId);
      }
      if (
        cmd.isHls === false &&
        !cmd.preserveHls &&
        window.hlsManager &&
        typeof window.hlsManager.detach === 'function'
      ) {
        window.hlsManager.detach(domId);
      }
      if (typeof cmd.muted === 'boolean') {
        video.muted = cmd.muted;
      }
      if (typeof cmd.playbackRate === 'number' && Number.isFinite(cmd.playbackRate)) {
        try {
          video.playbackRate = cmd.playbackRate;
        } catch (_) {}
      }
      if (cmd.isActive) {
        if (typeof cmd.resumeSecs === 'number' && cmd.resumeSecs >= 5.0) {
          try {
            const max =
              Number.isFinite(video.duration) && video.duration > 0
                ? video.duration
                : cmd.resumeSecs;
            video.currentTime = Math.max(0, Math.min(cmd.resumeSecs, max));
          } catch (_) {}
        }
        if (cmd.shouldPlay === false) {
          try {
            video.pause();
          } catch (_) {}
          return;
        }
        try {
          await video.play();
          if (isStale()) {
            try {
              video.pause();
              video.muted = true;
            } catch (_) {}
            return;
          }
          safeEmit({ type: 'play_outcome', domId, outcome: 'playing' });
        } catch (err) {
          if (isStale()) {
            try {
              video.pause();
              video.muted = true;
            } catch (_) {}
            return;
          }
          if (err && err.name === 'NotAllowedError' && !video.muted) {
            video.muted = true;
            try {
              await video.play();
              if (isStale()) {
                try {
                  video.pause();
                  video.muted = true;
                } catch (_) {}
                return;
              }
              safeEmit({ type: 'play_outcome', domId, outcome: 'muted-autoplay' });
            } catch (_) {
              if (isStale()) return;
              safeEmit({ type: 'play_outcome', domId, outcome: 'blocked' });
            }
          } else if (err && err.name === 'AbortError') {
            safeEmit({ type: 'play_outcome', domId, outcome: 'aborted' });
          } else {
            safeEmit({
              type: 'play_outcome',
              domId,
              outcome: 'error:' + (err && err.message ? err.message : 'play failed'),
            });
          }
        }
      } else {
        try {
          video.pause();
        } catch (_) {}
        if (video.currentTime > 0.1) {
          try {
            video.currentTime = 0;
          } catch (_) {}
        }
      }
    }

    function abortInFlightPrefetch() {
      state.prefetchLoopGen += 1;
      state.prefetchLoopActive = false;
      if (state.prefetchAbort) {
        try {
          state.prefetchAbort.abort();
        } catch (_) {}
        state.prefetchAbort = null;
      }
      state.prefetchInFlightUrl = null;
      state.prefetchInFlightBytes = 0;
    }

    async function runPrefetchLoop() {
      if (state.disposed || state.prefetchPaused || state.prefetchLoopActive) return;
      const myGen = ++state.prefetchLoopGen;
      state.prefetchLoopActive = true;
      const isStale = () => state.disposed || state.prefetchLoopGen !== myGen;
      try {
        while (
          !isStale() &&
          !state.prefetchPaused &&
          state.prefetchQueue.length > 0
        ) {
          const job = state.prefetchQueue.shift();
          if (!job || !job.url) continue;
          const url = job.url;
          const maxBytes = job.maxBytes || state.prefetchMaxClipBytes;
          const orig = originOf(url);
          if (orig && nonCorsOrigins.has(orig)) continue;
          const coolUntil = state.prefetchCooldowns.get(url) || 0;
          if (coolUntil > Date.now()) continue;
          const cached = await hasCachedUrl(url);
          if (isStale()) return;
          if (cached) {
            if (job.materializeSlot) {
              await materializeSlotObjectUrl(url, true);
              if (isStale()) return;
            }
            continue;
          }

          const ctrl = new AbortController();
          state.prefetchAbort = ctrl;
          state.prefetchInFlightUrl = url;
          state.prefetchInFlightBytes = 0;

          let stallTimer = null;
          let totalTimer = null;
          const armStall = () => {
            if (stallTimer) clearTimeout(stallTimer);
            stallTimer = setTimeout(() => ctrl.abort(), STALL_IDLE_ABORT_MS);
          };
          totalTimer = setTimeout(() => ctrl.abort(), PER_CLIP_TIMEOUT_MS);
          armStall();

          const startedAt = performance.now();
          let shouldMaterialize = false;
          try {
            const resp = await fetch(url, {
              method: 'GET',
              mode: 'cors',
              credentials: 'omit',
              signal: ctrl.signal,
            });
            if (isStale()) return;
            if (!resp.ok) {
              state.prefetchCooldowns.set(url, Date.now() + 60_000);
              continue;
            }
            const cc = (resp.headers.get('Cache-Control') || '').toLowerCase();
            if (cc.includes('no-store')) continue;
            const cl = parseInt(resp.headers.get('Content-Length') || '0', 10);
            if (Number.isFinite(cl) && cl > maxBytes) {
              continue;
            }
            const ct = resp.headers.get('Content-Type') || 'video/mp4';
            if (!resp.body || !resp.body.getReader) {
              const blob = await resp.blob();
              if (isStale() || ctrl.signal.aborted) return;
              if (blob.size <= maxBytes) {
                const ok = await storePrefetchedBlob(url, blob, ct);
                if (isStale() || ctrl.signal.aborted) return;
                if (ok) {
                  const elapsedMs = Math.max(1, Math.round(performance.now() - startedAt));
                  if (blob.size >= 65536) {
                    safeEmit({ type: 'prefetch_metric', bytes: blob.size, elapsedMs });
                  }
                  shouldMaterialize = Boolean(job.materializeSlot);
                }
              }
            } else {
              const reader = resp.body.getReader();
              const chunks = [];
              let received = 0;
              let oversized = false;
              while (true) {
                const step = await reader.read();
                if (isStale() || ctrl.signal.aborted) {
                  try {
                    reader.cancel();
                  } catch (_) {}
                  return;
                }
                if (step.done) break;
                if (step.value && step.value.byteLength > 0) {
                  armStall();
                  received += step.value.byteLength;
                  state.prefetchInFlightBytes = received;
                  if (received > maxBytes) {
                    oversized = true;
                    ctrl.abort();
                    try {
                      reader.cancel();
                    } catch (_) {}
                    break;
                  }
                  chunks.push(step.value);
                }
              }
              if (!oversized && received > 0 && !ctrl.signal.aborted && !isStale()) {
                const blob = new Blob(chunks, { type: ct });
                const ok = await storePrefetchedBlob(url, blob, ct);
                if (isStale() || ctrl.signal.aborted) return;
                if (ok) {
                  const elapsedMs = Math.max(1, Math.round(performance.now() - startedAt));
                  if (received >= 65536) {
                    safeEmit({ type: 'prefetch_metric', bytes: received, elapsedMs });
                  }
                  shouldMaterialize = Boolean(job.materializeSlot);
                }
              }
            }
          } catch (err) {
            if (isStale()) return;
            if (err && err.name === 'TypeError' && !ctrl.signal.aborted) {
              // Likely a non-CORS origin — remember for the session so we never retry-spam.
              if (orig) nonCorsOrigins.add(orig);
            }
          } finally {
            if (stallTimer) clearTimeout(stallTimer);
            if (totalTimer) clearTimeout(totalTimer);
            if (state.prefetchAbort === ctrl) {
              state.prefetchAbort = null;
              state.prefetchInFlightUrl = null;
              state.prefetchInFlightBytes = 0;
            }
          }

          // Clear in-flight state before materializing so fresh lookahead never self-deadlocks.
          if (shouldMaterialize && !ctrl.signal.aborted && !isStale()) {
            await materializeSlotObjectUrl(url, true);
            if (isStale()) return;
          }
        }
      } finally {
        if (state.prefetchLoopGen === myGen) {
          state.prefetchLoopActive = false;
        }
      }
    }

    async function materializeSlotObjectUrl(url, skipCoalesce) {
      if (!url || state.disposed) return;
      if (state.slotObjectUrls.has(url)) {
        safeEmit({
          type: 'slot_object_url',
          url,
          objectUrl: state.slotObjectUrls.get(url),
        });
        return;
      }
      // Coalesce if this URL is currently mid-prefetch (external callers only).
      if (!skipCoalesce && state.prefetchInFlightUrl === url) {
        const graceMs = state.prefetchInFlightBytes < 384 * 1024 ? 350 : 900;
        const deadline = Date.now() + graceMs;
        while (state.prefetchInFlightUrl === url && Date.now() < deadline && !state.disposed) {
          await new Promise((r) => setTimeout(r, 40));
        }
        if (state.disposed) return;
        if (state.prefetchInFlightUrl === url) {
          abortInFlightPrefetch();
          return;
        }
      }
      const blob = await getCachedBlob(url);
      if (!blob || state.disposed) return;
      if (state.slotObjectUrls.has(url)) {
        safeEmit({
          type: 'slot_object_url',
          url,
          objectUrl: state.slotObjectUrls.get(url),
        });
        return;
      }
      // Keep at most 2 live slot Object URLs to bound Web/Safari memory.
      while (state.slotObjectUrls.size >= 2) {
        const firstKey = state.slotObjectUrls.keys().next().value;
        const oldObj = state.slotObjectUrls.get(firstKey);
        state.slotObjectUrls.delete(firstKey);
        try {
          URL.revokeObjectURL(oldObj);
        } catch (_) {}
        safeEmit({ type: 'slot_blob_revoked', url: firstKey, blobUrl: oldObj });
      }
      const objUrl = URL.createObjectURL(blob);
      state.slotObjectUrls.set(url, objUrl);
      safeEmit({ type: 'slot_object_url', url, objectUrl: objUrl });
    }

    function releaseSlotObjectUrl(url) {
      if (!url) return;
      const objUrl = state.slotObjectUrls.get(url);
      if (objUrl) {
        state.slotObjectUrls.delete(url);
        try {
          URL.revokeObjectURL(objUrl);
        } catch (_) {}
      }
    }

    async function probeUrl(reqId, url) {
      if (!url) {
        safeEmit({ type: 'probe_result', reqId, status: 0, retryAfterSecs: null, corsOpaque: true });
        return;
      }
      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), 2500);
      try {
        let resp = await fetch(url, {
          method: 'HEAD',
          mode: 'cors',
          credentials: 'omit',
          signal: ctrl.signal,
        });
        if (resp.status === 405 || resp.status === 501) {
          resp = await fetch(url, {
            method: 'GET',
            mode: 'cors',
            credentials: 'omit',
            headers: { Range: 'bytes=0-0' },
            signal: ctrl.signal,
          });
        }
        const raRaw = resp.headers.get('Retry-After');
        const ra = raRaw ? parseInt(raRaw, 10) : NaN;
        safeEmit({
          type: 'probe_result',
          reqId,
          status: resp.status || 0,
          retryAfterSecs: Number.isFinite(ra) && ra > 0 ? ra : null,
          corsOpaque: false,
        });
      } catch (_) {
        safeEmit({
          type: 'probe_result',
          reqId,
          status: 0,
          retryAfterSecs: null,
          corsOpaque: true,
        });
      } finally {
        clearTimeout(timer);
      }
    }

    async function fetchAuthorizedBlob(reqId, domId, url, authHeader) {
      if (state.disposed) return;
      const prevCtrl = state.authAbortControllers.get(domId);
      if (prevCtrl) {
        try {
          prevCtrl.abort();
        } catch (_) {}
      }
      const ctrl = new AbortController();
      state.authAbortControllers.set(domId, ctrl);
      const timer = setTimeout(() => ctrl.abort(), 20000);
      try {
        const resp = await fetch(url, {
          method: 'GET',
          mode: 'cors',
          credentials: 'omit',
          cache: 'no-store',
          headers: { Authorization: authHeader },
          signal: ctrl.signal,
        });
        if (state.disposed || ctrl.signal.aborted) return;
        if (!resp.ok) {
          safeEmit({
            type: 'auth_blob_result',
            reqId,
            domId,
            objectUrl: null,
            error: 'HTTP ' + resp.status,
          });
          return;
        }
        const cl = parseInt(resp.headers.get('Content-Length') || '0', 10);
        if (Number.isFinite(cl) && cl > MAX_AUTH_BLOB_BYTES) {
          ctrl.abort();
          safeEmit({
            type: 'auth_blob_result',
            reqId,
            domId,
            objectUrl: null,
            error: 'Authorized video exceeds 32 MiB direct buffer limit',
          });
          return;
        }
        const ct = resp.headers.get('Content-Type') || 'video/mp4';
        let blob;
        if (resp.body && typeof resp.body.getReader === 'function') {
          const reader = resp.body.getReader();
          const chunks = [];
          let received = 0;
          while (true) {
            const step = await reader.read();
            if (state.disposed || ctrl.signal.aborted) {
              try {
                reader.cancel();
              } catch (_) {}
              return;
            }
            if (step.done) break;
            if (step.value && step.value.byteLength > 0) {
              received += step.value.byteLength;
              if (received > MAX_AUTH_BLOB_BYTES) {
                ctrl.abort();
                try {
                  reader.cancel();
                } catch (_) {}
                safeEmit({
                  type: 'auth_blob_result',
                  reqId,
                  domId,
                  objectUrl: null,
                  error: 'Authorized video exceeds 32 MiB direct buffer limit',
                });
                return;
              }
              chunks.push(step.value);
            }
          }
          blob = new Blob(chunks, { type: ct });
        } else {
          blob = await resp.blob();
          if (state.disposed || ctrl.signal.aborted) return;
          if (blob.size > MAX_AUTH_BLOB_BYTES) {
            safeEmit({
              type: 'auth_blob_result',
              reqId,
              domId,
              objectUrl: null,
              error: 'Authorized video exceeds 32 MiB direct buffer limit',
            });
            return;
          }
        }
        if (state.disposed || ctrl.signal.aborted) return;
        const prev = state.authObjectUrls.get(domId);
        if (prev) {
          try {
            URL.revokeObjectURL(prev);
          } catch (_) {}
        }
        const objUrl = URL.createObjectURL(blob);
        if (state.disposed || ctrl.signal.aborted) {
          try {
            URL.revokeObjectURL(objUrl);
          } catch (_) {}
          return;
        }
        state.authObjectUrls.set(domId, objUrl);
        safeEmit({
          type: 'auth_blob_result',
          reqId,
          domId,
          objectUrl: objUrl,
          error: null,
        });
      } catch (err) {
        if (state.disposed || ctrl.signal.aborted) return;
        safeEmit({
          type: 'auth_blob_result',
          reqId,
          domId,
          objectUrl: null,
          error: err && err.message ? err.message : 'Authorization fetch failed',
        });
      } finally {
        clearTimeout(timer);
        if (state.authAbortControllers.get(domId) === ctrl) {
          state.authAbortControllers.delete(domId);
        }
      }
    }

    function emitNetworkInfo() {
      try {
        const conn = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
        safeEmit({
          type: 'network_info',
          saveData: Boolean(conn && conn.saveData),
          effectiveType: (conn && conn.effectiveType) || '4g',
        });
      } catch (_) {}
    }

    function attachStageListeners() {
      const container = getContainer();

      const onFocusIn = () => {
        safeEmit({ type: 'editable_focus', active: isEditableEl(document.activeElement) });
      };
      const onFocusOut = () => {
        setTimeout(() => {
          safeEmit({ type: 'editable_focus', active: isEditableEl(document.activeElement) });
        }, 0);
      };
      document.addEventListener('focusin', onFocusIn, true);
      document.addEventListener('focusout', onFocusOut, true);
      state.cleanups.push(() => {
        document.removeEventListener('focusin', onFocusIn, true);
        document.removeEventListener('focusout', onFocusOut, true);
      });

      const onVisibility = () => {
        const hidden = Boolean(document.hidden);
        if (hidden) {
          abortInFlightPrefetch();
          const el = getVideo(state.activeDomId);
          if (el && !el.paused && !el.ended) {
            state.hiddenPausedByUs = true;
            try {
              el.pause();
            } catch (_) {}
          } else {
            state.hiddenPausedByUs = false;
          }
          safeEmit({ type: 'visibility_change', hidden: true });
        } else {
          safeEmit({ type: 'visibility_change', hidden: false });
          if (state.hiddenPausedByUs && !state.userPaused && !state.modalOpen) {
            state.hiddenPausedByUs = false;
            const el = getVideo(state.activeDomId);
            if (el) {
              try {
                const p = el.play();
                if (p && typeof p.catch === 'function') p.catch(() => {});
              } catch (_) {}
            }
          }
        }
      };
      document.addEventListener('visibilitychange', onVisibility);
      state.cleanups.push(() => document.removeEventListener('visibilitychange', onVisibility));

      const conn = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
      if (conn && typeof conn.addEventListener === 'function') {
        conn.addEventListener('change', emitNetworkInfo);
        state.cleanups.push(() => conn.removeEventListener('change', emitNetworkInfo));
      }

      const desktopMq =
        window.matchMedia && typeof window.matchMedia === 'function'
          ? window.matchMedia('(min-width: 1024px)')
          : null;
      const emitViewport = () => {
        try {
          safeEmit({
            type: 'viewport_change',
            isDesktop: Boolean(desktopMq ? desktopMq.matches : window.innerWidth >= 1024),
          });
        } catch (_) {}
      };
      if (desktopMq) {
        if (typeof desktopMq.addEventListener === 'function') {
          desktopMq.addEventListener('change', emitViewport);
          state.cleanups.push(() => desktopMq.removeEventListener('change', emitViewport));
        } else if (typeof desktopMq.addListener === 'function') {
          desktopMq.addListener(emitViewport);
          state.cleanups.push(() => desktopMq.removeListener(emitViewport));
        }
      }

      if (container) {
        const onTouchStart = (e) => {
          if (state.modalOpen || isNoSwipeTarget(e.target)) {
            state.touchTracking = false;
            return;
          }
          if (e.touches.length === 2) {
            clearHoldTimer();
            state.touchTracking = false;
            state.pinchStartDist = touchDistance(e.touches[0], e.touches[1]);
            state.pinchTriggered = false;
            return;
          }
          if (e.touches.length !== 1) return;
          const t = e.touches[0];
          state.touchTracking = true;
          state.touchStartY = t.clientY;
          state.touchStartX = t.clientX;
          state.touchStartMs = Date.now();
          state.dragY = 0;
          state.rawDragY = 0;
          state.isVerticalDrag = false;

          clearHoldTimer();
          state.holdTimer = setTimeout(() => {
            if (!state.touchTracking || state.isVerticalDrag || state.modalOpen) return;
            state.peekActive = true;
            const el = getVideo(state.activeDomId);
            if (el && !el.paused && !el.ended) {
              state.peekPausedByUs = true;
              try {
                el.pause();
              } catch (_) {}
            } else {
              state.peekPausedByUs = false;
            }
            safeEmit({ type: 'peek_change', active: true });
          }, HOLD_PEEK_MS);
        };

        const onTouchMove = (e) => {
          if (e.touches.length === 2 && state.pinchStartDist > 0 && !state.pinchTriggered) {
            const dist = touchDistance(e.touches[0], e.touches[1]);
            if (Math.abs(dist - state.pinchStartDist) >= PINCH_THRESHOLD_PX) {
              state.pinchTriggered = true;
              safeEmit({ type: 'pinch_toggle_immersive' });
            }
            return;
          }
          if (!state.touchTracking || e.touches.length !== 1) return;
          const t = e.touches[0];
          const dy = t.clientY - state.touchStartY;
          const dx = t.clientX - state.touchStartX;
          if (!state.isVerticalDrag && Math.abs(dy) > 10 && Math.abs(dy) > Math.abs(dx)) {
            state.isVerticalDrag = true;
            clearHoldTimer();
            if (state.peekActive) endHoldPeek();
          }
          if (!state.isVerticalDrag) return;
          if (e.cancelable) e.preventDefault();
          state.rawDragY = dy;
          const atEdge = (state.atTop && dy > 0) || (state.atBottom && dy < 0);
          state.dragY = atEdge ? dy * 0.28 : Math.max(-280, Math.min(280, dy));
          applySlotTransforms(state.dragY, false);
        };

        const onTouchEnd = (e) => {
          state.pinchStartDist = 0;
          state.pinchTriggered = false;
          if (state.peekActive) {
            endHoldPeek();
          }
          clearHoldTimer();
          if (!state.touchTracking) return;
          state.touchTracking = false;

          const dy = state.dragY;
          const rawDy = state.rawDragY;
          const wasDrag = state.isVerticalDrag;
          state.dragY = 0;
          state.rawDragY = 0;
          state.isVerticalDrag = false;
          if (!wasDrag) return;

          const dt = Math.max(1, Date.now() - state.touchStartMs);
          const velocity = Math.abs(dy) / dt;
          applySlotTransforms(0, true);

          if (state.atTop && rawDy >= 82) {
            safeEmit({ type: 'pull_refresh' });
          } else if (dy <= -64 || (dy <= -32 && velocity >= 0.45)) {
            if (state.nextDomId) {
              const curEl = getVideo(state.activeDomId);
              const muted = curEl ? curEl.muted : false;
              trySyncPlayDom(state.nextDomId, muted);
            }
            safeEmit({ type: 'swipe_step', delta: 1 });
          } else if (!state.atTop && (dy >= 64 || (dy >= 32 && velocity >= 0.45))) {
            if (state.prevDomId) {
              const curEl = getVideo(state.activeDomId);
              const muted = curEl ? curEl.muted : false;
              trySyncPlayDom(state.prevDomId, muted);
            }
            safeEmit({ type: 'swipe_step', delta: -1 });
          }
        };

        const onTouchCancel = () => {
          state.pinchStartDist = 0;
          state.pinchTriggered = false;
          endHoldPeek();
          state.touchTracking = false;
          state.dragY = 0;
          state.rawDragY = 0;
          state.isVerticalDrag = false;
          applySlotTransforms(0, true);
        };

        container.addEventListener('touchstart', onTouchStart, { passive: true });
        container.addEventListener('touchmove', onTouchMove, { passive: false });
        container.addEventListener('touchend', onTouchEnd, { passive: true });
        container.addEventListener('touchcancel', onTouchCancel, { passive: true });
        state.cleanups.push(() => {
          container.removeEventListener('touchstart', onTouchStart);
          container.removeEventListener('touchmove', onTouchMove);
          container.removeEventListener('touchend', onTouchEnd);
          container.removeEventListener('touchcancel', onTouchCancel);
        });
      }

      startStaleWatchdog();
      emitNetworkInfo();
      emitViewport();
      onFocusIn();
    }

    function clearMediaSession() {
      try {
        if ('mediaSession' in navigator) {
          navigator.mediaSession.metadata = null;
          navigator.mediaSession.playbackState = 'none';
          for (const action of ['play', 'pause', 'nexttrack', 'previoustrack']) {
            try {
              navigator.mediaSession.setActionHandler(action, null);
            } catch (_) {}
          }
        }
      } catch (_) {}
    }

    function handleCommand(cmd) {
      if (!cmd || state.disposed) return;
      switch (cmd.cmd) {
        case 'set_stage_meta': {
          const prevActive = state.activeDomId;
          state.activeDomId = cmd.activeDomId || '';
          state.nextDomId = cmd.nextDomId || '';
          state.prevDomId = cmd.prevDomId || '';
          state.atTop = Boolean(cmd.atTop);
          state.atBottom = Boolean(cmd.atBottom);
          state.modalOpen = Boolean(cmd.modalOpen);
          if (state.activeDomId !== prevActive) {
            state.activeGen += 1;
          }
          if (state.activeDomId) {
            bindActiveVideoListeners(state.activeDomId);
          }
          break;
        }
        case 'configure_slot':
          configureSlot(cmd);
          break;
        case 'toggle_play_pause': {
          const domId = cmd.domId || state.activeDomId;
          const el = getVideo(domId);
          if (!el) break;
          if (!el.paused && !el.ended) {
            state.userPaused = true;
            try {
              el.pause();
            } catch (_) {}
            safeEmit({ type: 'play_outcome', domId, outcome: 'paused' });
          } else {
            state.userPaused = false;
            try {
              el.play()
                .then(() => safeEmit({ type: 'play_outcome', domId, outcome: 'playing' }))
                .catch((err) => {
                  if (err && err.name === 'NotAllowedError' && !el.muted) {
                    el.muted = true;
                    el.play()
                      .then(() => safeEmit({ type: 'play_outcome', domId, outcome: 'muted-autoplay' }))
                      .catch(() => safeEmit({ type: 'play_outcome', domId, outcome: 'blocked' }));
                  } else {
                    safeEmit({ type: 'play_outcome', domId, outcome: 'blocked' });
                  }
                });
            } catch (_) {}
          }
          break;
        }
        case 'set_muted': {
          const domId = cmd.domId || state.activeDomId;
          const el = getVideo(domId);
          if (el) el.muted = Boolean(cmd.muted);
          break;
        }
        case 'set_playback_rate': {
          const domId = cmd.domId || state.activeDomId;
          const el = getVideo(domId);
          if (el && typeof cmd.rate === 'number' && Number.isFinite(cmd.rate)) {
            try {
              el.playbackRate = cmd.rate;
            } catch (_) {}
          }
          break;
        }
        case 'seek': {
          const domId = cmd.domId || state.activeDomId;
          const el = getVideo(domId);
          if (!el) break;
          const dur = Number.isFinite(el.duration) && el.duration > 0 ? el.duration : 0;
          let target = 0;
          if (typeof cmd.fraction === 'number' && dur > 0) {
            target = Math.max(0, Math.min(1, cmd.fraction)) * dur;
          } else if (typeof cmd.deltaSecs === 'number') {
            target = Math.max(0, Math.min(dur > 0 ? dur : 1e9, (el.currentTime || 0) + cmd.deltaSecs));
          } else if (typeof cmd.secs === 'number') {
            target = Math.max(0, Math.min(dur > 0 ? dur : cmd.secs, cmd.secs));
          }
          try {
            el.currentTime = target;
            updateProgressDom(target, dur);
          } catch (_) {}
          break;
        }
        case 'set_scrubbing':
          state.scrubbing = Boolean(cmd.scrubbing);
          break;
        case 'set_cues':
          if (cmd.domId) {
            state.cuesByDomId.set(cmd.domId, Array.isArray(cmd.cues) ? cmd.cues : []);
            state.lastCaptionText = '';
          }
          break;
        case 'prefetch_sync':
          state.prefetchPaused = Boolean(cmd.paused);
          if (typeof cmd.maxClipBytes === 'number' && cmd.maxClipBytes > 0) {
            state.prefetchMaxClipBytes = cmd.maxClipBytes;
          }
          if (cmd.abortInFlight) {
            abortInFlightPrefetch();
          }
          state.prefetchQueue = Array.isArray(cmd.jobs) ? cmd.jobs.slice() : [];
          if (!state.prefetchPaused) {
            runPrefetchLoop();
          }
          break;
        case 'ensure_slot_url':
          materializeSlotObjectUrl(cmd.url);
          break;
        case 'release_slot_url':
          releaseSlotObjectUrl(cmd.url);
          break;
        case 'trim_cache':
          abortInFlightPrefetch();
          if (cmd.critical) {
            clearAllPrefetchCaches();
            for (const [u, obj] of state.slotObjectUrls.entries()) {
              if (u !== cmd.keepUrl) {
                try {
                  URL.revokeObjectURL(obj);
                } catch (_) {}
                state.slotObjectUrls.delete(u);
                safeEmit({ type: 'slot_blob_revoked', url: u, blobUrl: obj });
              }
            }
          } else {
            pruneWebCache(Math.floor(MAX_WEB_CACHE_BYTES / 2), Math.floor(MAX_WEB_CACHE_ENTRIES / 2));
          }
          break;
        case 'clear_cache':
          abortInFlightPrefetch();
          clearAllPrefetchCaches();
          break;
        case 'probe_url':
          probeUrl(cmd.reqId, cmd.url);
          break;
        case 'fetch_auth_blob':
          fetchAuthorizedBlob(cmd.reqId, cmd.domId, cmd.url, cmd.authHeader);
          break;
        case 'set_media_session':
          try {
            if ('mediaSession' in navigator) {
              if (typeof MediaMetadata !== 'undefined') {
                navigator.mediaSession.metadata = new MediaMetadata({
                  title: cmd.title || 'Short',
                  artist: cmd.artist || '',
                  album: 'nostr.blue Verts',
                  artwork: cmd.artwork
                    ? [{ src: cmd.artwork, sizes: '512x512', type: 'image/jpeg' }]
                    : [],
                });
              }
              navigator.mediaSession.playbackState = cmd.playing ? 'playing' : 'paused';
              navigator.mediaSession.setActionHandler('play', () =>
                safeEmit({ type: 'media_session_action', action: 'play' })
              );
              navigator.mediaSession.setActionHandler('pause', () =>
                safeEmit({ type: 'media_session_action', action: 'pause' })
              );
              navigator.mediaSession.setActionHandler('nexttrack', () =>
                safeEmit({ type: 'media_session_action', action: 'next' })
              );
              navigator.mediaSession.setActionHandler('previoustrack', () =>
                safeEmit({ type: 'media_session_action', action: 'prev' })
              );
            }
          } catch (_) {}
          break;
        case 'clear_media_session':
          clearMediaSession();
          break;
        case 'dispose':
          disposeInstance(state.id);
          break;
        default:
          break;
      }
    }

    function destroy() {
      if (state.disposed) return;
      state.disposed = true;
      state.activeGen += 1;
      state.slotGen.clear();
      clearHoldTimer();
      detachActiveVideoListeners();
      if (state.staleTimer !== null) {
        clearInterval(state.staleTimer);
        state.staleTimer = null;
      }
      abortInFlightPrefetch();
      for (const ctrl of state.authAbortControllers.values()) {
        try {
          ctrl.abort();
        } catch (_) {}
      }
      state.authAbortControllers.clear();
      for (const fn of state.cleanups) {
        try {
          fn();
        } catch (_) {}
      }
      state.cleanups = [];
      for (const obj of state.slotObjectUrls.values()) {
        try {
          URL.revokeObjectURL(obj);
        } catch (_) {}
      }
      state.slotObjectUrls.clear();
      for (const obj of state.authObjectUrls.values()) {
        try {
          URL.revokeObjectURL(obj);
        } catch (_) {}
      }
      state.authObjectUrls.clear();
      state.cuesByDomId.clear();
      clearMediaSession();
    }

    attachStageListeners();
    return { handleCommand, destroy };
  }

  function disposeInstance(instanceId) {
    const ctrl = instances.get(instanceId);
    if (ctrl) {
      instances.delete(instanceId);
      ctrl.destroy();
    }
  }

  window.vertsStage = {
    __version: 1,
    mount(instanceId, containerId, emit) {
      disposeInstance(instanceId);
      const ctrl = createController(instanceId, containerId, emit);
      instances.set(instanceId, ctrl);
      return ctrl;
    },
    send(instanceId, cmd) {
      const ctrl = instances.get(instanceId);
      if (ctrl) ctrl.handleCommand(cmd);
    },
    dispose: disposeInstance,
    clearAllCaches: clearAllPrefetchCaches,
    trimAllCaches(critical) {
      if (critical) {
        clearAllPrefetchCaches();
      } else {
        pruneWebCache(Math.floor(MAX_WEB_CACHE_BYTES / 2), Math.floor(MAX_WEB_CACHE_ENTRIES / 2));
      }
    },
  };
})();
