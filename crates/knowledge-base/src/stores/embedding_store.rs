//! Embedding Store — NKBIP-02 Vector Embeddings (`kind 1987`)
//!
//! Parses, caches, queries, and compares NKBIP-02 vector embedding label events:
//! - Source event reference (`e` tag)
//! - Model name & optional download link (`model` tag)
//! - Content type (`type`: `text` | `image` | `audio` | `video`)
//! - Comma-separated float vector (`vector` tag, tolerating optional JSON `[...]` brackets)
//! - Semantic similarity matching restricted strictly to identical `(model, dimensions)` pairs.

use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::relay;
use crate::stores::social::wot_store;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{Nip19Event, ToBech32};
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

/// Kind 1987 — Vector Embedding (NKBIP-02)
pub const KIND_EMBEDDING: u16 = 1987;

/// Minimum cosine similarity threshold for showing a related item.
const MIN_RELATED_SIMILARITY: f32 = 0.25;
/// Hard cap on embedding vector dimensions to prevent untrusted-event OOM DoS.
const MAX_EMBEDDING_DIMS: usize = 4_096;
/// Maximum cached source event buckets in `EMBEDDINGS_CACHE`.
const EMBEDDINGS_CACHE_CAPACITY: usize = 256;
/// Maximum embeddings retained per source event ID.
const MAX_EMBEDDINGS_PER_SOURCE: usize = 16;
/// Maximum distinct models tracked in `KNOWN_MODELS`.
const KNOWN_MODELS_CAPACITY: usize = 64;

/// Parsed NKBIP-02 Kind 1987 embedding event.
#[derive(Clone, Debug)]
pub struct EmbeddingEvent {
    pub event_id: String,
    /// Pubkey hex of the event author who published this embedding.
    pub author_pubkey: String,
    /// Creation timestamp (seconds).
    pub created_at: u64,
    /// Hex ID of the embedded source event (`e` tag).
    pub source_event_id: String,
    /// Model name/version (`model` tag [1]).
    pub model: String,
    /// Optional model download link (`model` tag [2]).
    pub model_download: Option<String>,
    /// Embedding float vector.
    pub vector: Vec<f32>,
    /// Vector dimensions (`dims` tag or `vector.len()`).
    pub dimensions: usize,
    /// Optional text snippet (`source` tag).
    pub source_text: Option<String>,
    /// Optional model verification hash (`hash` tag).
    pub model_hash: Option<String>,
}

impl PartialEq for EmbeddingEvent {
    fn eq(&self, other: &Self) -> bool {
        self.event_id == other.event_id
    }
}

/// Model metadata for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingModel {
    pub name: String,
    pub download_url: Option<String>,
    pub dimensions: usize,
    pub hash: Option<String>,
}

/// Resolved semantically related event for UI display ("Related via Embeddings").
#[derive(Clone, Debug, PartialEq)]
pub struct RelatedEmbeddingHit {
    pub source_event_id: String,
    pub model: String,
    pub dimensions: usize,
    pub score: f32,
    pub kind: u16,
    pub title: String,
    /// Canonical in-app address (`naddr1…` for addressable kinds, `nevent1…` otherwise).
    pub address: String,
}

/// Bounded LRU embeddings cache (keyed by lowercase source event ID -> list of embeddings).
pub static EMBEDDINGS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, Vec<EmbeddingEvent>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(EMBEDDINGS_CACHE_CAPACITY).unwrap(),
    ))
});

/// Bounded LRU of known embedding models discovered across fetched events.
pub static KNOWN_MODELS: std::sync::LazyLock<std::sync::Mutex<LruCache<String, EmbeddingModel>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(
            NonZeroUsize::new(KNOWN_MODELS_CAPACITY).unwrap(),
        ))
    });

pub fn get_cached_embeddings(source_event_id: &str) -> Vec<EmbeddingEvent> {
    EMBEDDINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&source_event_id.to_ascii_lowercase())
        .cloned()
        .unwrap_or_default()
}

pub fn cache_embeddings(source_event_id: &str, mut embeddings: Vec<EmbeddingEvent>) {
    embeddings.truncate(MAX_EMBEDDINGS_PER_SOURCE);
    record_models(&embeddings);
    EMBEDDINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(source_event_id.to_ascii_lowercase(), embeddings);
}

pub fn add_embedding_to_cache(embedding: EmbeddingEvent) {
    record_models(std::slice::from_ref(&embedding));
    let mut cache = EMBEDDINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let key = embedding.source_event_id.to_ascii_lowercase();
    if let Some(entry) = cache.get_mut(&key) {
        if !entry.iter().any(|e| e.event_id == embedding.event_id)
            && entry.len() < MAX_EMBEDDINGS_PER_SOURCE
        {
            entry.push(embedding);
        }
    } else {
        cache.put(key, vec![embedding]);
    }
}

fn record_models(embeddings: &[EmbeddingEvent]) {
    if embeddings.is_empty() {
        return;
    }
    let mut models = KNOWN_MODELS.lock().unwrap_or_else(|e| e.into_inner());
    for emb in embeddings {
        if models.peek(&emb.model).is_none() {
            models.put(
                emb.model.clone(),
                EmbeddingModel {
                    name: emb.model.clone(),
                    download_url: emb.model_download.clone(),
                    dimensions: emb.dimensions,
                    hash: emb.model_hash.clone(),
                },
            );
        }
    }
}

/// Clear all in-memory embedding caches (invoked by `account_reset.rs` on logout).
pub fn clear_cache() {
    EMBEDDINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    KNOWN_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Parse a NKBIP-02 Kind 1987 event into an [`EmbeddingEvent`].
///
/// Tolerates both plain CSV (`"0.1, -0.2, 0.3"`) and JSON-bracketed (`"[0.1, -0.2, 0.3]"`)
/// vectors per the NKBIP-02 spec examples.
pub fn parse_embedding_event(event: &NostrEvent) -> Option<EmbeddingEvent> {
    if event.kind.as_u16() != KIND_EMBEDDING {
        return None;
    }
    let mut source_event_id: Option<String> = None;
    let mut model: Option<String> = None;
    let mut model_download: Option<String> = None;
    let mut vector: Vec<f32> = Vec::new();
    let mut dimensions: Option<usize> = None;
    let mut source_text: Option<String> = None;
    let mut model_hash: Option<String> = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("e") => {
                source_event_id = slice
                    .get(1)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| EventId::from_hex(s).is_ok());
            }
            Some("model") => {
                model = slice
                    .get(1)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && s.len() <= 256);
                model_download = slice
                    .get(2)
                    .map(|s| s.trim().to_string())
                    .filter(|s| nostrblue_protocol::validation::is_valid_http_url(s));
            }
            Some("vector") => {
                if let Some(v) = slice.get(1) {
                    let trimmed = v.trim().trim_start_matches('[').trim_end_matches(']');
                    let mut parsed = Vec::new();
                    for piece in trimmed.split(',') {
                        if parsed.len() >= MAX_EMBEDDING_DIMS {
                            // Reject oversized hostile vectors instead of allocating unboundedly.
                            return None;
                        }
                        if let Ok(f) = piece.trim().parse::<f32>()
                            && f.is_finite()
                        {
                            parsed.push(f);
                        }
                    }
                    vector = parsed;
                }
            }
            Some("dims") => {
                dimensions = slice.get(1).and_then(|s| s.trim().parse().ok());
            }
            Some("source") => {
                source_text = slice.get(1).map(|s| s.to_string());
            }
            Some("hash") => {
                model_hash = slice.get(1).map(|s| s.to_string());
            }
            _ => {}
        }
    }

    let source_event_id = source_event_id?;
    let model = model?;
    if vector.is_empty() || vector.len() > MAX_EMBEDDING_DIMS {
        return None;
    }
    // Reject mismatched declared dimensions vs actual parsed vector length.
    if let Some(declared_dims) = dimensions
        && declared_dims != vector.len()
    {
        return None;
    }
    let dimensions = vector.len();
    Some(EmbeddingEvent {
        event_id: event.id.to_hex(),
        author_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        source_event_id,
        model,
        model_download,
        vector,
        dimensions,
        source_text,
        model_hash,
    })
}

/// Build filter for embeddings referencing a source event ID.
pub fn embeddings_filter(source_event_id: &str) -> Option<Filter> {
    let event_id = EventId::from_hex(source_event_id).ok()?;
    Some(
        Filter::new()
            .kind(Kind::Custom(KIND_EMBEDDING))
            .event(event_id),
    )
}

/// Build filter for recent Kind 1987 embeddings.
///
/// Note: NKBIP-02 `model` is a multi-character tag (not relay-indexable via `#m`, which
/// belongs to NKBIP-06 MIME types), so model filtering is performed client-side after fetch.
pub fn recent_embeddings_filter(limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_EMBEDDING))
        .limit(limit)
}

/// Query DB + connected READ relays + `KNOWLEDGE_BASE` GOSSIP relays for Kind 1987 events.
async fn fetch_embedding_events_with_kb(filter: Filter) -> StdResult<Vec<NostrEvent>, String> {
    let mut combined = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(8))
        .await
        .unwrap_or_default();

    if let Some(client) = nostr_client::get_client() {
        let kb_urls = relay::specialty::ensure_knowledge_relays_connected(
            &client,
            &[],
            Duration::from_secs(4),
        )
        .await;
        let targets: Vec<(RelayUrl, Vec<Filter>)> = kb_urls
            .into_iter()
            .map(|url| (url, vec![filter.clone()]))
            .collect();
        if !targets.is_empty()
            && let Ok(kb_events) =
                nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery).await
        {
            combined.extend(kb_events);
        }
    }

    let mut seen = HashSet::new();
    combined.retain(|e| seen.insert(e.id));
    Ok(combined)
}

/// Fetch embeddings for a specific source event ID.
pub async fn fetch_embeddings_for_event(
    source_event_id: &str,
) -> StdResult<Vec<EmbeddingEvent>, String> {
    let cached = get_cached_embeddings(source_event_id);
    if !cached.is_empty() {
        return Ok(cached);
    }
    let filter = embeddings_filter(source_event_id)
        .ok_or_else(|| format!("Invalid event ID: {source_event_id}"))?;

    let events = fetch_embedding_events_with_kb(filter).await?;
    let embeddings: Vec<EmbeddingEvent> = events.iter().filter_map(parse_embedding_event).collect();
    if !embeddings.is_empty() {
        cache_embeddings(source_event_id, embeddings.clone());
    }
    Ok(embeddings)
}

/// Fetch recent embeddings matching an exact `model` name (client-filtered because `model` is multi-char).
pub async fn fetch_embeddings_by_model(
    model: &str,
    limit: usize,
) -> StdResult<Vec<EmbeddingEvent>, String> {
    let fetch_limit = (limit.saturating_mul(4)).clamp(50, 400);
    let events = fetch_embedding_events_with_kb(recent_embeddings_filter(fetch_limit)).await?;
    let mut matching: Vec<EmbeddingEvent> = Vec::new();
    for ev in &events {
        if let Some(emb) = parse_embedding_event(ev) {
            add_embedding_to_cache(emb.clone());
            if emb.model == model {
                matching.push(emb);
            }
        }
    }
    matching.truncate(limit);
    Ok(matching)
}

fn embedding_trust_tier(
    emb: &EmbeddingEvent,
    source_author_hex: Option<&str>,
    my_pubkey: Option<&str>,
    wot_active: bool,
) -> u8 {
    if source_author_hex.is_some_and(|a| a.eq_ignore_ascii_case(&emb.author_pubkey)) {
        return 3;
    }
    if my_pubkey.is_some_and(|me| me.eq_ignore_ascii_case(&emb.author_pubkey)) {
        return 2;
    }
    if wot_active && wot_store::is_known_or_trusted(&emb.author_pubkey) {
        return 1;
    }
    0
}

/// Find semantically related Nostr events for `source_event_id` using NKBIP-02 `kind 1987` vectors.
///
/// Returns an empty `Vec` quickly when no embedding exists for `source_event_id` so UI panels
/// remain completely hidden on un-embedded documents. Compares strictly within the exact same
/// `(model, dimensions)` vector space, preferring source-author / self / WoT embeddings over
/// arbitrary untrusted publishers.
pub async fn fetch_related_events_for_source(
    source_event_id: &str,
    limit: usize,
) -> StdResult<Vec<RelatedEmbeddingHit>, String> {
    let mut source_embeddings = fetch_embeddings_for_event(source_event_id).await?;
    if source_embeddings.is_empty() {
        return Ok(Vec::new());
    }

    // Resolve source event author (from local event cache / DB) to prefer author-signed embeddings.
    let source_author_hex: Option<String> = EventId::from_hex(source_event_id).ok().and_then(|eid| {
        crate::stores::event_cache::get_note(&eid).map(|n| n.event.pubkey.to_hex())
    });
    let source_author_hex = match source_author_hex {
        Some(pk) => Some(pk),
        None => {
            if let (Ok(eid), Some(client)) =
                (EventId::from_hex(source_event_id), nostr_client::get_client())
            {
                client
                    .database()
                    .event_by_id(&eid)
                    .await
                    .ok()
                    .flatten()
                    .map(|ev| ev.pubkey.to_hex())
            } else {
                None
            }
        }
    };

    let my_pubkey = crate::stores::auth_store::get_pubkey();
    let wot_active = wot_store::is_wot_active();
    source_embeddings.sort_compact_by(|a, b| {
        let ta = embedding_trust_tier(
            a,
            source_author_hex.as_deref(),
            my_pubkey.as_deref(),
            wot_active,
        );
        let tb = embedding_trust_tier(
            b,
            source_author_hex.as_deref(),
            my_pubkey.as_deref(),
            wot_active,
        );
        tb.cmp(&ta).then_with(|| b.created_at.cmp(&a.created_at))
    });
    let anchor = &source_embeddings[0];

    let target_model = anchor.model.clone();
    let target_dims = anchor.vector.len();
    let source_lc = source_event_id.to_ascii_lowercase();

    // Gather cached candidates first, then supplement with a bounded network fetch for this model.
    let mut candidates: Vec<EmbeddingEvent> = {
        let cache = EMBEDDINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .iter()
            .flat_map(|(_, v)| v.iter())
            .filter(|e| {
                e.model == target_model
                    && e.vector.len() == target_dims
                    && e.source_event_id.to_ascii_lowercase() != source_lc
            })
            .cloned()
            .collect()
    };

    if candidates.len() < limit.saturating_mul(2)
        && let Ok(remote) = fetch_embeddings_by_model(&target_model, 100).await
    {
        let mut seen: HashSet<String> = candidates.iter().map(|c| c.event_id.clone()).collect();
        for emb in remote {
            if emb.vector.len() == target_dims
                && emb.source_event_id.to_ascii_lowercase() != source_lc
                && seen.insert(emb.event_id.clone())
            {
                candidates.push(emb);
            }
        }
    }

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // Rank by cosine similarity, keeping the best score per distinct `source_event_id`.
    let mut best_by_source: HashMap<String, (EmbeddingEvent, f32)> = HashMap::new();
    for cand in candidates {
        let score = cosine_similarity(&anchor.vector, &cand.vector);
        if score < MIN_RELATED_SIMILARITY || !score.is_finite() {
            continue;
        }
        let key = cand.source_event_id.to_ascii_lowercase();
        match best_by_source.get(&key) {
            Some((_, prev)) if *prev >= score => {}
            _ => {
                best_by_source.insert(key, (cand, score));
            }
        }
    }

    let mut ranked: Vec<(EmbeddingEvent, f32)> = best_by_source.into_values().collect();
    ranked.sort_compact_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked.truncate(limit);

    if ranked.is_empty() {
        return Ok(Vec::new());
    }

    // Batch-resolve target source events by ID to hydrate titles and in-app routes.
    let ids: Vec<EventId> = ranked
        .iter()
        .filter_map(|(e, _)| EventId::from_hex(&e.source_event_id).ok())
        .collect();
    let mut resolved_events: HashMap<String, NostrEvent> = HashMap::new();
    if !ids.is_empty() {
        let filter = Filter::new().ids(ids);
        if let Ok(events) = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(6)).await {
            for ev in events {
                resolved_events.insert(ev.id.to_hex(), ev);
            }
        }
        if resolved_events.len() < ranked.len()
            && let Some(client) = nostr_client::get_client()
        {
            let kb_urls = relay::specialty::ensure_knowledge_relays_connected(
                &client,
                &[],
                Duration::from_secs(4),
            )
            .await;
            let targets: Vec<(RelayUrl, Vec<Filter>)> = kb_urls
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            if !targets.is_empty()
                && let Ok(kb_evs) =
                    nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery)
                        .await
            {
                for ev in kb_evs {
                    resolved_events.entry(ev.id.to_hex()).or_insert(ev);
                }
            }
        }
    }

    let mut hits = Vec::new();
    for (emb, score) in ranked {
        let key = emb.source_event_id.to_ascii_lowercase();
        let Some(ev) = resolved_events.get(&key) else {
            continue;
        };
        let kind = ev.kind.as_u16();
        let title = ev
            .tags
            .iter()
            .find_map(|t| {
                let s = t.as_slice();
                if matches!(s.first().map(|k| k.as_str()), Some("title" | "subject")) {
                    s.get(1).filter(|v| !v.trim().is_empty()).cloned()
                } else {
                    None
                }
            })
            .or_else(|| ev.tags.identifier())
            .or_else(|| emb.source_text.clone())
            .unwrap_or_else(|| {
                let snippet: String = ev.content.trim().chars().take(60).collect();
                if snippet.is_empty() {
                    format!("Kind {kind} event")
                } else {
                    snippet
                }
            });
        let address = if let Some(d_tag) = ev.tags.identifier()
            && (30_000..40_000).contains(&kind)
        {
            Coordinate::new(ev.kind, ev.pubkey)
                .identifier(d_tag)
                .to_bech32()
                .unwrap_or_else(|_| ev.id.to_hex())
        } else {
            Nip19Event::new(ev.id)
                .author(ev.pubkey)
                .kind(ev.kind)
                .to_bech32()
                .unwrap_or_else(|_| ev.id.to_hex())
        };
        hits.push(RelatedEmbeddingHit {
            source_event_id: key,
            model: emb.model,
            dimensions: emb.dimensions,
            score,
            kind,
            title,
            address,
        });
    }

    Ok(hits)
}

/// Calculate cosine similarity between two vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_embedding_strips_json_brackets() {
        let keys = Keys::generate();
        let src = "a".repeat(64);
        let ev = EventBuilder::new(Kind::Custom(KIND_EMBEDDING), "")
            .tags([
                Tag::custom("e", vec![src.clone()]),
                Tag::custom("model", vec!["nomic-embed-text-v1.5"]),
                Tag::custom("type", vec!["text"]),
                Tag::custom("vector", vec!["[0.5, -0.25, 1.0]"]),
                Tag::custom("norm", vec!["true"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_embedding_event(&ev).expect("should parse bracketed vector");
        assert_eq!(parsed.source_event_id, src);
        assert_eq!(parsed.model, "nomic-embed-text-v1.5");
        assert_eq!(parsed.vector, vec![0.5, -0.25, 1.0]);
        assert_eq!(parsed.dimensions, 3);
    }

    #[test]
    fn test_cosine_similarity_same_vector() {
        let v = vec![1.0, 2.0, 3.0];
        let similarity = cosine_similarity(&v, &v);
        assert!((similarity - 1.0).abs() < 0.0001);
    }

    #[test]
    fn test_cosine_similarity_orthogonal() {
        let a = vec![1.0, 0.0];
        let b = vec![0.0, 1.0];
        let similarity = cosine_similarity(&a, &b);
        assert!(similarity.abs() < 0.0001);
    }
}
