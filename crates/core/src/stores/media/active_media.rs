//! Active inline media coordinator, full NIP-92 `imeta` parser, Blossom HTTPS
//! failover candidate builder, and O(1) per-URL aspect-ratio cache.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::event::{imeta_fields, parse_dimensions};
use dioxus::prelude::*;
use dioxus_stores::Store;
use nostr::event::Tag;
use nostr_blossom::bud03;
use std::collections::{HashMap, HashSet};

/// Parsed NIP-92 `imeta` metadata for a single media URL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImetaEntry {
    pub url: String,
    pub dim: Option<(u32, u32)>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub alt: Option<String>,
    pub fallbacks: Vec<String>,
    pub sha256: Option<String>,
}

/// Parse all `imeta` tags on an event into a URL-keyed map.
pub fn parse_imeta_map(tags: &[Tag]) -> HashMap<String, ImetaEntry> {
    let mut map = HashMap::new();
    for tag in tags {
        if tag.kind() != "imeta" {
            continue;
        }
        let mut entry = ImetaEntry::default();
        for (key, value) in imeta_fields(tag) {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                continue;
            }
            match key {
                "url" => entry.url = trimmed.to_string(),
                "dim" => {
                    entry.dim = parse_dimensions(trimmed)
                        .and_then(|(w, h)| u32::try_from(w).ok().zip(u32::try_from(h).ok()))
                        .filter(|&(w, h)| w > 0 && h > 0);
                }
                "blurhash" => entry.blurhash = Some(trimmed.to_string()),
                "thumbhash" => entry.thumbhash = Some(trimmed.to_string()),
                "alt" => entry.alt = Some(trimmed.to_string()),
                "fallback" => {
                    if !entry.fallbacks.iter().any(|existing| existing == trimmed) {
                        entry.fallbacks.push(trimmed.to_string());
                    }
                }
                "x" if is_hex_sha256(trimmed) => {
                    entry.sha256 = Some(trimmed.to_ascii_lowercase());
                }
                _ => {}
            }
        }
        if !entry.url.is_empty() {
            map.insert(entry.url.clone(), entry);
        }
    }
    map
}

/// Return true if `s` is a valid 64-character hex SHA-256 digest.
pub fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Extract `(sha256_hex, optional_extension_without_dot)` from a plain HTTPS
/// Blossom URL path like `https://host/<64hex>.jpg` or `https://host/<64hex>`.
pub fn extract_blossom_sha256_and_ext(url: &str) -> Option<(String, Option<String>)> {
    let hash = bud03::extract_sha256(url)?.to_string();
    let parsed = url::Url::parse(url).ok()?;
    let ext = parsed
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .and_then(|last| {
            let lower = last.to_ascii_lowercase();
            lower
                .strip_prefix(&hash)
                .and_then(|rest| rest.strip_prefix('.'))
                .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
                .map(|e| e.to_string())
        });
    Some((hash, ext))
}

/// Build an ordered, deduplicated list of failover URLs to try after
/// `primary_url` fails to load:
/// 1. Explicit `imeta` `fallback` URLs
/// 2. Cached Blossom URL for the blob's SHA-256 (if any, passed via `cached_hit`)
/// 3. Candidate URLs constructed from Blossom servers (`<server>/<sha256>[.<ext>]`)
pub fn build_blossom_failover_urls(
    primary_url: &str,
    fallbacks: &[String],
    explicit_sha256: Option<&str>,
    cached_hit: Option<&str>,
    server_urls: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(primary_url.to_string());

    let mut push_if_valid = |candidate: String| {
        let trimmed = candidate.trim();
        if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
            && seen.insert(trimmed.to_string())
        {
            out.push(trimmed.to_string());
        }
    };

    for fb in fallbacks {
        push_if_valid(fb.clone());
    }
    if let Some(hit) = cached_hit {
        push_if_valid(hit.to_string());
    }

    let extracted = extract_blossom_sha256_and_ext(primary_url);
    let sha_opt = explicit_sha256
        .filter(|s| is_hex_sha256(s))
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| extracted.as_ref().map(|(h, _)| h.clone()));
    let ext_opt = extracted.and_then(|(_, ext)| ext);

    let mut local_prepend: Option<String> = None;
    if let Some(ref sha) = sha_opt
        && crate::stores::media::blossom_store::is_local_cache_available()
        && let Some(local_url) = crate::stores::media::blossom_store::build_local_cache_url(
            sha,
            ext_opt.as_deref(),
            server_urls,
            &[],
        )
    {
        local_prepend = Some(local_url);
    }

    if let Some(sha) = sha_opt {
        // De-prioritize servers probed as Offline so healthy mirrors win immediately.
        let mut healthy: Vec<&String> = Vec::with_capacity(server_urls.len());
        let mut offline: Vec<&String> = Vec::new();
        for server in server_urls {
            if crate::stores::media::blossom_store::servers::is_server_known_offline(server) {
                offline.push(server);
            } else {
                healthy.push(server);
            }
        }
        for server in healthy.into_iter().chain(offline) {
            let base = server.trim().trim_end_matches('/');
            if base.is_empty() {
                continue;
            }
            let normalized = if base.contains("://") {
                base.to_string()
            } else {
                format!("https://{base}")
            };
            if let Some(ref ext) = ext_opt {
                push_if_valid(format!("{normalized}/{sha}.{ext}"));
            }
            push_if_valid(format!("{normalized}/{sha}"));
        }
    }

    if let Some(local_url) = local_prepend
        && seen.insert(local_url.clone())
    {
        out.insert(0, local_url);
    }

    out
}

/// O(1) per-URL reactive cache of discovered `(width, height)` dimensions so
/// revisiting notes reserves the exact `aspect-ratio` with zero CLS.
const MEDIA_ASPECT_CAPACITY: usize = 2048;

pub static MEDIA_ASPECT_CACHE: GlobalEntityStore<String, (u32, u32)> =
    Global::new(|| EntityMap::new(MEDIA_ASPECT_CAPACITY));

/// Subscribe O(1) to the cached `(width, height)` for `url`.
pub fn get_cached_aspect_tracked(url: &str) -> Option<(u32, u32)> {
    dioxus::core::Runtime::try_current()?;
    MEDIA_ASPECT_CACHE.resolve().get_tracked(url)
}

/// Record discovered intrinsic `(width, height)` for `url`.
pub fn record_aspect_ratio(url: &str, width: u32, height: u32) {
    if width == 0 || height == 0 || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    MEDIA_ASPECT_CACHE
        .resolve()
        .insert_entry(url.to_string(), (width, height));
}

/// Global single-active-video state tracked via Dioxus 0.7 `GlobalStore`.
#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct ActiveMediaState {
    pub active_video_id: Option<String>,
    pub muted: bool,
    pub audio_focus_taken: bool,
}

impl Default for ActiveMediaState {
    fn default() -> Self {
        Self {
            active_video_id: None,
            muted: true,
            audio_focus_taken: false,
        }
    }
}

pub static ACTIVE_MEDIA: Global<Store<ActiveMediaState>, ActiveMediaState> =
    Global::new(ActiveMediaState::default);

const VIDEO_COORDINATOR_JS: &str = r#"
(function() {
  if (window.__nbVideoCoordinator) return;
  // Map<id, { el: HTMLVideoElement, ratio: number }> — storing the DOM element
  // reference directly ensures `unregister(id)` (invoked from Dioxus `use_drop`
  // AFTER DOM node removal) can still release hardware video decoder buffers.
  const observed = new Map();
  let rafPending = false;
  let audioFocusTaken = false;

  function programmaticPause(el) {
    if (!el || el.paused) return;
    el.dataset.nbProgrammaticPause = "true";
    el.pause();
  }

  function hydrateVideo(el) {
    if (!el) return;
    const targetSrc = el.dataset.nbVideoSrc;
    if (!targetSrc) return;
    if (el.getAttribute("src") !== targetSrc) {
      el.preload = "metadata";
      el.src = targetSrc;
    }
  }

  function releaseVideo(el) {
    if (!el) return;
    programmaticPause(el);
    if (el.hasAttribute("src")) {
      el.removeAttribute("src");
      try { el.load(); } catch (_) {}
    }
  }

  let scrollAttached = false;

  function ensureScrollListener() {
    if (!scrollAttached) {
      scrollAttached = true;
      window.addEventListener("scroll", schedulePick, { passive: true });
    }
  }

  function maybeDetachScrollListener() {
    if (scrollAttached && observed.size === 0) {
      scrollAttached = false;
      window.removeEventListener("scroll", schedulePick);
    }
  }

  function pickCenterVideo() {
    rafPending = false;
    if (observed.size === 0) {
      maybeDetachScrollListener();
      return;
    }
    if (document.hidden || audioFocusTaken) {
      pauseAll();
      return;
    }
    const vh = window.innerHeight || 800;
    const center = vh * 0.5;
    let bestEl = null;
    let bestDist = Infinity;

    for (const [id, entry] of observed.entries()) {
      const el = (entry && entry.el) || document.getElementById(id);
      if (!el || !el.isConnected) {
        if (el) releaseVideo(el);
        observed.delete(id);
        continue;
      }
      const rect = el.getBoundingClientRect();
      // Release far-offscreen decoder buffers (> 2000px away from viewport)
      // while keeping videos within the 1000px hydration runway ready.
      if (rect.bottom < -2000 || rect.top > vh + 2000) {
        releaseVideo(el);
        continue;
      }
      if (rect.bottom >= -1000 && rect.top <= vh + 1000) {
        hydrateVideo(el);
      }
      if (entry.ratio < 0.5) continue;
      if (rect.height <= 0 || rect.bottom <= 0 || rect.top >= vh) continue;
      const mid = rect.top + rect.height * 0.5;
      const dist = Math.abs(mid - center);
      if (dist < bestDist) {
        bestDist = dist;
        bestEl = el;
      }
    }

    for (const [id, entry] of observed.entries()) {
      const el = (entry && entry.el) || document.getElementById(id);
      if (!el) continue;
      if (el === bestEl) {
        hydrateVideo(el);
        if (el.dataset.nbUserPaused === "true") continue;
        if (el.dataset.nbUserUnmuted !== "true") {
          el.muted = true;
        }
        if (el.paused) {
          const p = el.play();
          if (p && typeof p.catch === "function") p.catch(() => {});
        }
      } else if (!el.paused) {
        programmaticPause(el);
      }
    }
    if (observed.size === 0) {
      maybeDetachScrollListener();
    }
  }

  function schedulePick() {
    if (observed.size === 0) {
      maybeDetachScrollListener();
      return;
    }
    if (!rafPending) {
      rafPending = true;
      requestAnimationFrame(pickCenterVideo);
    }
  }

  function pauseAll() {
    for (const [id, entry] of observed.entries()) {
      const el = (entry && entry.el) || document.getElementById(id);
      if (el && !el.paused) {
        programmaticPause(el);
      }
    }
  }

  const observer = typeof IntersectionObserver !== "undefined"
    ? new IntersectionObserver((entries) => {
        for (const e of entries) {
          if (e.target && e.target.id && observed.has(e.target.id)) {
            const prev = observed.get(e.target.id);
            observed.set(e.target.id, { el: e.target, ratio: e.intersectionRatio });
          }
        }
        schedulePick();
      }, { threshold: [0, 0.25, 0.5, 0.75, 1.0] })
    : null;

  // Hydrate `<video>` `src` + `preload="metadata"` 1000px ahead of the viewport
  // so first-frame `#t=0.1` paints before reaching screen without decoding
  // offscreen videos far down the feed.
  const hydrateObserver = typeof IntersectionObserver !== "undefined"
    ? new IntersectionObserver((entries) => {
        for (const e of entries) {
          if (e.isIntersecting && e.target) {
            hydrateVideo(e.target);
          }
        }
      }, { rootMargin: "1000px 0px" })
    : null;

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) pauseAll();
    else if (observed.size > 0) schedulePick();
  });

  window.__nbVideoCoordinator = {
    register(id) {
      const el = document.getElementById(id);
      if (!el) return;
      if (!observed.has(id)) {
        observed.set(id, { el, ratio: 0 });
        if (observer) observer.observe(el);
        if (hydrateObserver) hydrateObserver.observe(el);
        else hydrateVideo(el);
        el.addEventListener("play", () => {
          hydrateVideo(el);
          audioFocusTaken = false;
          delete el.dataset.nbUserPaused;
          delete el.dataset.nbProgrammaticPause;
          for (const [otherId, otherEntry] of observed.entries()) {
            if (otherId !== id) {
              const other = (otherEntry && otherEntry.el) || document.getElementById(otherId);
              if (other && !other.paused) programmaticPause(other);
            }
          }
        });
        el.addEventListener("pause", () => {
          if (el.dataset.nbProgrammaticPause === "true") {
            delete el.dataset.nbProgrammaticPause;
          } else if (!el.ended) {
            el.dataset.nbUserPaused = "true";
          }
        });
        el.addEventListener("volumechange", () => {
          if (!el.muted) el.dataset.nbUserUnmuted = "true";
        });
      } else {
        const entry = observed.get(id);
        entry.el = el;
        const rect = el.getBoundingClientRect();
        const vh = window.innerHeight || 800;
        if (rect.bottom >= -1000 && rect.top <= vh + 1000) {
          hydrateVideo(el);
        }
      }
      ensureScrollListener();
      schedulePick();
    },
    unregister(id) {
      const entry = observed.get(id);
      const el = (entry && entry.el) || document.getElementById(id);
      if (el) {
        if (observer) observer.unobserve(el);
        if (hydrateObserver) hydrateObserver.unobserve(el);
        releaseVideo(el);
      }
      observed.delete(id);
      maybeDetachScrollListener();
    },
    pauseAll(takenAudioFocus) {
      if (takenAudioFocus) audioFocusTaken = true;
      pauseAll();
    },
    releaseAudioFocus() {
      audioFocusTaken = false;
      schedulePick();
    }
  };
})();
"#;

static VIDEO_COORDINATOR_INJECTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Register a mounted inline `<video id="...">` with the single shared
/// viewport-center coordinator (works on Web WASM, Desktop, and Android WebView).
pub fn register_inline_video(dom_id: &str) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let id_json = serde_json::to_string(dom_id).unwrap_or_else(|_| "\"\"".to_string());
    let script = if !VIDEO_COORDINATOR_INJECTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        format!(
            "{VIDEO_COORDINATOR_JS}\nif (window.__nbVideoCoordinator) {{ window.__nbVideoCoordinator.register({id_json}); }}"
        )
    } else {
        format!(
            "if (window.__nbVideoCoordinator) {{ window.__nbVideoCoordinator.register({id_json}); }}"
        )
    };
    let _ = document::eval(&script);
}

/// Unregister an unmounted inline `<video id="...">` from the coordinator.
pub fn unregister_inline_video(dom_id: &str) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let id_json = serde_json::to_string(dom_id).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!(
        "if (window.__nbVideoCoordinator) {{ window.__nbVideoCoordinator.unregister({id_json}); }}"
    );
    let _ = document::eval(&script);
}

/// Pause all inline feed videos (called when music/podcast/voice playback
/// takes audio focus or when navigating away).
pub fn pause_all_inline_videos() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    ACTIVE_MEDIA.resolve().write().audio_focus_taken = true;
    let _ = document::eval(
        "if (window.__nbVideoCoordinator) { window.__nbVideoCoordinator.pauseAll(true); }",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_imeta_map_extracts_all_media_fields() {
        let sha = "a".repeat(64);
        let tag = Tag::parse([
            "imeta".to_string(),
            "url https://cdn.example.com/photo.jpg".to_string(),
            "dim 1600x900".to_string(),
            "blurhash LEHV6nWB2yk8pyo0adR*.7kCMdnj".to_string(),
            "thumbhash 1QcSHQRnh493V4dIh4eXh1h4kJUI".to_string(),
            "alt Sunset over mountains".to_string(),
            format!("x {sha}"),
            "fallback https://mirror1.example.com/photo.jpg".to_string(),
            "fallback https://mirror2.example.com/photo.jpg".to_string(),
        ])
        .expect("valid imeta tag");

        let map = parse_imeta_map(&[tag]);
        let entry = map
            .get("https://cdn.example.com/photo.jpg")
            .expect("entry present");
        assert_eq!(entry.dim, Some((1600, 900)));
        assert_eq!(
            entry.blurhash.as_deref(),
            Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj")
        );
        assert_eq!(
            entry.thumbhash.as_deref(),
            Some("1QcSHQRnh493V4dIh4eXh1h4kJUI")
        );
        assert_eq!(entry.alt.as_deref(), Some("Sunset over mountains"));
        assert_eq!(entry.sha256.as_deref(), Some(sha.as_str()));
        assert_eq!(
            entry.fallbacks,
            vec![
                "https://mirror1.example.com/photo.jpg".to_string(),
                "https://mirror2.example.com/photo.jpg".to_string(),
            ]
        );
    }

    #[test]
    fn build_blossom_failover_urls_orders_imeta_then_cache_then_servers() {
        let sha = "0123456789abcdef".repeat(4);
        let primary = format!("https://dead.example/{sha}.webp");
        let fallbacks = vec!["https://fallback.example/img.webp".to_string()];
        let servers = vec![
            "https://blossom.primal.net/".to_string(),
            "cdn.satellite.earth".to_string(),
        ];

        let urls = build_blossom_failover_urls(
            &primary,
            &fallbacks,
            None,
            Some(&format!("https://cached.example/{sha}.webp")),
            &servers,
        );

        assert_eq!(urls[0], "https://fallback.example/img.webp");
        assert_eq!(urls[1], format!("https://cached.example/{sha}.webp"));
        assert_eq!(urls[2], format!("https://blossom.primal.net/{sha}.webp"));
        assert_eq!(urls[3], format!("https://blossom.primal.net/{sha}"));
        assert_eq!(urls[4], format!("https://cdn.satellite.earth/{sha}.webp"));
        assert_eq!(urls[5], format!("https://cdn.satellite.earth/{sha}"));
    }
}
