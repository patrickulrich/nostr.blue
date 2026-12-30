//! NIP-92 `imeta` attachment registry.
//!
//! Upload/pick flows register metadata for every media file they hand to a
//! composer (keyed by URL); the publish paths drain the registry, emitting
//! one `["imeta", "url …", "m …", …]` tag per attachment whose URL appears
//! in the note content as an **exact URL token** (NIP-92: clients MAY
//! ignore imetas that do not match a content URL — match tokens by
//! equality, not by substring). This keeps the
//! `MediaUploader`/`GifPicker` → composer wiring unchanged: everything
//! still flows through plain URL strings.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use crate::utils::parsing::content_parser::extract_content_urls;

/// Registry cap: keeps the map bounded when users upload-and-cancel or
/// compose many attachments across sessions (LRU-style, oldest dropped).
const MAX_ENTRIES: usize = 30;

/// Metadata for one attached media file (BUD-08/NIP-92 fields).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImetaAttachment {
    /// URL as it will appear in the note content (registry key).
    pub url: String,
    pub mime_type: Option<String>,
    /// SHA-256 of the media bytes (`x` field).
    pub sha256: Option<String>,
    /// SHA-256 of the original pre-transform file (`ox` field).
    pub original_sha256: Option<String>,
    /// Size in bytes.
    pub size: Option<u64>,
    /// Pixel (width, height) (`dim` field, `"WxH"`).
    pub dim: Option<(u32, u32)>,
    /// Media duration in seconds (`duration` field, NIP-71).
    pub duration: Option<f64>,
    /// Cover / poster thumbnail URL (`image` field, NIP-71).
    pub image: Option<String>,
    pub blurhash: Option<String>,
    /// Compact base64 ThumbHash placeholder (`thumbhash` field).
    pub thumbhash: Option<String>,
    pub alt: Option<String>,
    /// Server-provided BUD-08 `nip94` descriptor fields (authoritative;
    /// keys not covered above — e.g. `magnet`, `i` — are passed through).
    pub nip94: Vec<(String, String)>,
}

/// Pending attachments keyed by URL.
static IMETA_ATTACHMENTS: LazyLock<Mutex<HashMap<String, ImetaAttachment>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Register (or replace) the metadata for one attachment URL.
pub fn register_attachment(attachment: ImetaAttachment) {
    if attachment.url.is_empty() {
        return;
    }
    let mut map = IMETA_ATTACHMENTS.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_ENTRIES && !map.contains_key(&attachment.url) {
        // Drop the oldest entry (HashMap order is unspecified but stable
        // enough for a cache; the cap only guards unbounded growth).
        if let Some(oldest) = map.keys().next().cloned() {
            map.remove(&oldest);
        }
    }
    map.insert(attachment.url.clone(), attachment);
}

/// Update (or record) the NIP-92 `alt` description for an attached media URL.
pub fn set_alt_text(url: &str, alt: Option<String>) {
    let url = url.trim();
    if url.is_empty() {
        return;
    }
    let cleaned = alt
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut map = IMETA_ATTACHMENTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = map.get_mut(url) {
        entry.alt = cleaned;
    } else if cleaned.is_some() {
        if map.len() >= MAX_ENTRIES
            && let Some(oldest) = map.keys().next().cloned()
        {
            map.remove(&oldest);
        }
        map.insert(
            url.to_string(),
            ImetaAttachment {
                url: url.to_string(),
                alt: cleaned,
                ..Default::default()
            },
        );
    }
}

/// Read the currently registered `alt` description for `url`, if any.
pub fn get_alt_text(url: &str) -> Option<String> {
    IMETA_ATTACHMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(url.trim())
        .and_then(|entry| entry.alt.clone())
}

/// Peek a cloned copy of the registered [`ImetaAttachment`] for `url`, if any.
pub fn peek_attachment(url: &str) -> Option<ImetaAttachment> {
    IMETA_ATTACHMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(url.trim())
        .cloned()
}

/// Merge client-extracted video metadata (`dim`, `duration`, `image`, `blurhash`,
/// `thumbhash`) into the pending `imeta` attachment for `url`, creating an entry
/// if none exists yet. Preserves existing upload fields (`sha256`, `size`, `m`,
/// `nip94`) and only updates fields passed as `Some(...)`.
pub fn update_video_metadata(
    url: &str,
    dim: Option<(u32, u32)>,
    duration: Option<f64>,
    image: Option<String>,
    blurhash: Option<String>,
    thumbhash: Option<String>,
) {
    let url = url.trim();
    if url.is_empty() {
        return;
    }
    let clean_image = image
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let clean_duration = duration.filter(|d| d.is_finite() && *d > 0.0);
    let clean_bh = blurhash
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let clean_th = thumbhash
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut map = IMETA_ATTACHMENTS.lock().unwrap_or_else(|e| e.into_inner());
    if !map.contains_key(url) && map.len() >= MAX_ENTRIES
        && let Some(oldest) = map.keys().next().cloned()
    {
        map.remove(&oldest);
    }
    let entry = map
        .entry(url.to_string())
        .or_insert_with(|| ImetaAttachment {
            url: url.to_string(),
            ..Default::default()
        });
    if let Some(d) = dim {
        entry.dim = Some(d);
    }
    if let Some(dur) = clean_duration {
        entry.duration = Some(dur);
    }
    if let Some(img) = clean_image {
        entry.image = Some(img);
    }
    if let Some(bh) = clean_bh {
        entry.blurhash = Some(bh);
    }
    if let Some(th) = clean_th {
        entry.thumbhash = Some(th);
    }
}

fn format_imeta_duration(secs: f64) -> Option<String> {
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    let rounded = (secs * 100.0).round() / 100.0;
    if (rounded.fract()).abs() < 1e-6 {
        Some(format!("{}", rounded as u64))
    } else {
        let s = format!("{rounded:.2}");
        Some(s.trim_end_matches('0').trim_end_matches('.').to_string())
    }
}


/// Remove the pending attachments that belong to `content`, keeping every
/// other entry.
///
/// Called from a composer reset with the composer's pre-clear content:
/// entries whose URL matches that content are this composer's (already
/// consumed by [`take_imeta_tags_for`] on the publish path), while the
/// remaining entries belong to OTHER coexisting composers and must survive
/// the reset. Matching uses the same exact-token rule as
/// [`take_imeta_tags_for`] — the two functions must agree.
pub fn clear_attachments_except(content: &str) {
    let tokens = extract_content_urls(content);
    IMETA_ATTACHMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|url, _| !tokens.iter().any(|token| token == url));
}

/// Build one raw `["imeta", "url …", …]` tag for an attachment.
///
/// NIP-92: the tag MUST have a `url` and at least one other field — returns
/// `None` when nothing else is known (the tag would be invalid).
/// Server-provided BUD-08 fields are preferred; locally-known values fill
/// gaps; `url` always first, then a stable field order.
fn build_imeta_tag(attachment: &ImetaAttachment) -> Option<Vec<String>> {
    let server: HashMap<&str, &str> = attachment
        .nip94
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let mut fields: Vec<(String, String)> = Vec::new();
    let mut push = |key: &str, value: Option<String>| {
        let value = value.or_else(|| server.get(key).map(|v| v.to_string()));
        if let Some(value) = value {
            fields.push((key.to_string(), value));
        }
    };
    push("m", attachment.mime_type.clone());
    push("x", attachment.sha256.clone());
    push("ox", attachment.original_sha256.clone());
    push(
        "size",
        attachment.size.map(|s| s.to_string()),
    );
    push(
        "dim",
        attachment
            .dim
            .map(|(w, h)| format!("{w}x{h}")),
    );
    push(
        "duration",
        attachment.duration.and_then(format_imeta_duration),
    );
    push("image", attachment.image.clone());
    push("blurhash", attachment.blurhash.clone());
    push("thumbhash", attachment.thumbhash.clone());
    push("alt", attachment.alt.clone());
    // Any server-provided field we did not cover (magnet, i, fallback…).
    // NIP-92/NIP-94 allow multiple distinct `fallback <url>` entries; all other
    // keys remain single-valued so server/local metadata is never duplicated.
    for (key, value) in &attachment.nip94 {
        if key == "url" {
            continue;
        }
        if key == "fallback" {
            if !fields.iter().any(|(k, v)| k == "fallback" && v == value) {
                fields.push((key.clone(), value.clone()));
            }
        } else if !fields.iter().any(|(k, _)| k == key) {
            fields.push((key.clone(), value.clone()));
        }
    }
    if fields.is_empty() {
        return None; // NIP-92: url alone is not a valid imeta tag.
    }
    let mut tag = vec![format!("url {}", attachment.url)];
    tag.extend(fields.into_iter().map(|(k, v)| format!("{k} {v}")));
    Some(tag)
}

/// The `imeta` fields registered for `url`, without removing the entry:
/// the same field strings [`take_imeta_tags_for`] hands the publish path
/// (`url …` first), or `None` when nothing is registered for that exact URL.
///
/// For paths that must read the descriptor before signing and only drain
/// the registry once the event is safely enqueued.
pub fn peek_imeta_fields_for(url: &str) -> Option<Vec<String>> {
    IMETA_ATTACHMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(url)
        .and_then(build_imeta_tag)
}

/// Return raw `["imeta", …]` tags for every pending attachment whose URL
/// appears in `content` as an exact URL token, and remove those entries
/// (publish consumes them). Substring containment is NOT enough: an
/// attachment for `https://cdn.example/a.png` must not be attached to a
/// note whose token is `https://cdn.example/a.png?w=64` (the
/// token-equality rule). Attachments that never matched stay
/// registered for a later publish.
pub fn take_imeta_tags_for(content: &str) -> Vec<Vec<String>> {
    let tokens = extract_content_urls(content);
    let mut map = IMETA_ATTACHMENTS.lock().unwrap_or_else(|e| e.into_inner());
    let used: Vec<String> = map
        .keys()
        .filter(|url| tokens.iter().any(|token| token == url.as_str()))
        .cloned()
        .collect();
    if used.is_empty() {
        return Vec::new();
    }
    let mut tags = Vec::with_capacity(used.len());
    for url in used {
        if let Some(attachment) = map.remove(&url)
            && let Some(mut tag) = build_imeta_tag(&attachment) {
                tag.insert(0, "imeta".to_string());
                tags.push(tag);
            }
    }
    tags
}

/// Convert raw imeta tags to `nostr::event::Tag`s (multi-value custom tag).
pub fn to_nostr_tags(raw: Vec<Vec<String>>) -> Vec<nostr::event::Tag> {
    raw.into_iter()
        .filter(|tag| tag.len() > 1)
        .map(|tag| nostr::event::Tag::custom("imeta", tag[1..].to_vec()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_attachment(url: &str) -> ImetaAttachment {
        ImetaAttachment {
            url: url.to_string(),
            mime_type: Some("image/png".to_string()),
            sha256: Some("ab".repeat(32)),
            original_sha256: None,
            size: Some(1234),
            dim: Some((800, 600)),
            duration: None,
            image: None,
            blurhash: None,
            thumbhash: None,
            alt: Some("A scenic photo overlooking the coast".to_string()),
            nip94: Vec::new(),
        }
    }

    #[test]
    fn builds_tag_with_url_first_and_known_fields() {
        let tag = build_imeta_tag(&test_attachment("https://cdn.example/a.png")).unwrap();
        assert_eq!(tag[0], "url https://cdn.example/a.png");
        assert_eq!(tag[1], "m image/png");
        assert_eq!(tag[2], format!("x {}", "ab".repeat(32)));
        assert_eq!(tag[3], "size 1234");
        assert_eq!(tag[4], "dim 800x600");
        assert_eq!(
            tag[5],
            "alt A scenic photo overlooking the coast"
        );
    }

    #[test]
    fn url_only_attachment_is_invalid_per_nip92() {
        let attachment = ImetaAttachment {
            url: "https://cdn.example/b.png".to_string(),
            ..Default::default()
        };
        assert!(build_imeta_tag(&attachment).is_none());
    }

    #[test]
    fn server_nip94_fields_preferred_and_passthrough() {
        let mut attachment = test_attachment("https://cdn.example/c.png");
        attachment.mime_type = None; // server knows better
        attachment.size = None;
        attachment.nip94 = vec![
            ("m".to_string(), "image/webp".to_string()),
            ("size".to_string(), "999".to_string()),
            ("magnet".to_string(), "magnet:?xt=urn:btih:xyz".to_string()),
            ("url".to_string(), "ignored-duplicate".to_string()),
        ];
        let tag = build_imeta_tag(&attachment).unwrap();
        assert!(tag.contains(&"m image/webp".to_string()));
        assert!(tag.contains(&"size 999".to_string()));
        assert!(tag.contains(&"magnet magnet:?xt=urn:btih:xyz".to_string()));
        assert_eq!(
            tag.iter()
                .filter(|f| f.starts_with("url "))
                .count(),
            1,
            "server url duplicate must not produce a second url field"
        );
    }

    #[test]
    fn preserves_multiple_distinct_fallback_urls() {
        let mut attachment = test_attachment("https://cdn.example/primary.png");
        attachment.nip94 = vec![
            (
                "fallback".to_string(),
                "https://mirror1.example/primary.png".to_string(),
            ),
            (
                "fallback".to_string(),
                "https://mirror2.example/primary.png".to_string(),
            ),
            (
                "fallback".to_string(),
                "https://mirror1.example/primary.png".to_string(),
            ),
        ];
        let tag = build_imeta_tag(&attachment).unwrap();
        let fallbacks: Vec<&String> = tag
            .iter()
            .filter(|f| f.starts_with("fallback "))
            .collect();
        assert_eq!(
            fallbacks,
            vec![
                &"fallback https://mirror1.example/primary.png".to_string(),
                &"fallback https://mirror2.example/primary.png".to_string(),
            ]
        );
    }

    // --- Registry tests ------------------------------------------------
    //
    // The registry is process-global; serialize mutating tests on a mutex so
    // parallel test threads don't wipe each other's fixtures.

    /// Serializes registry-mutating tests (the harness runs tests on
    /// parallel threads; `IMETA_ATTACHMENTS` is shared per-process).
    static REGISTRY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn take_imeta_tags_for_consumes_exact_token_matches() {
        let _lock = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let url = "https://imeta-take.example/a.png";
        register_attachment(test_attachment(url));

        // Exact token present → one tag, entry consumed.
        let tags = take_imeta_tags_for(&format!("look {url}!"));
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0][0], "imeta");
        assert_eq!(tags[0][1], format!("url {url}"));
        // Consumed by the publish: a second take finds nothing.
        assert!(take_imeta_tags_for(&format!("look {url}!")).is_empty());
    }

    #[test]
    fn take_imeta_tags_for_rejects_substring_matches() {
        let _lock = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let url = "https://imeta-substring.example/a.png";
        register_attachment(test_attachment(url));

        // Superstring token (url + extra query param): substring
        // containment holds, exact-token equality does not → no tag.
        let superstring = take_imeta_tags_for(&format!("look {url}?w=64"));
        assert!(
            superstring.is_empty(),
            "attachment must not match a superstring URL token"
        );
        // Neither does unrelated content.
        let unrelated = take_imeta_tags_for("no attachments here https://other.example/x.png");
        assert!(unrelated.is_empty());
        // The entry is still registered for a later publish with the
        // exact URL, and that later publish consumes it.
        let tags = take_imeta_tags_for(url);
        assert_eq!(tags.len(), 1);
        assert!(take_imeta_tags_for(url).is_empty());
    }

    #[test]
    fn clear_attachments_except_spares_other_composers_entries() {
        let _lock = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // Two coexisting composers: this one references `mine`, another
        // composer still pending on `other`.
        let mine = "https://imeta-except.example/mine.png";
        let other = "https://imeta-except.example/other.png";
        register_attachment(test_attachment(mine));
        register_attachment(test_attachment(other));

        clear_attachments_except(&format!("posting {mine}"));

        let map = IMETA_ATTACHMENTS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            !map.contains_key(mine),
            "entry referenced by the cleared content is removed"
        );
        assert!(
            map.contains_key(other),
            "entry belonging to another composer's content must survive"
        );
    }

    #[test]
    fn set_and_get_alt_text_updates_existing_or_creates_entry() {
        let _lock = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let existing = "https://imeta-alt.example/existing.png";
        register_attachment(test_attachment(existing));
        set_alt_text(existing, Some("  Sunset over mountain ridge  ".to_string()));
        assert_eq!(
            get_alt_text(existing).as_deref(),
            Some("Sunset over mountain ridge")
        );

        // Clearing alt sets it to None without dropping the rest of the entry.
        set_alt_text(existing, Some("   ".to_string()));
        assert_eq!(get_alt_text(existing), None);
        let tags = take_imeta_tags_for(existing);
        assert_eq!(tags.len(), 1);
        assert!(!tags[0].iter().any(|f| f.starts_with("alt ")));

        // Setting alt on an unregistered URL creates an imeta entry with alt.
        let pasted = "https://imeta-alt.example/pasted.jpg";
        set_alt_text(pasted, Some("Pasted chart".to_string()));
        assert_eq!(get_alt_text(pasted).as_deref(), Some("Pasted chart"));
        let pasted_tags = take_imeta_tags_for(pasted);
        assert_eq!(pasted_tags.len(), 1);
        assert!(pasted_tags[0].contains(&"alt Pasted chart".to_string()));
    }

    #[test]
    fn update_video_metadata_merges_fields_into_imeta() {
        let _lock = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let url = "https://imeta-video.example/clip.mp4";
        register_attachment(ImetaAttachment {
            url: url.to_string(),
            mime_type: Some("video/mp4".to_string()),
            sha256: Some("cd".repeat(32)),
            size: Some(987654),
            ..Default::default()
        });
        update_video_metadata(
            url,
            Some((1080, 1920)),
            Some(14.5),
            Some("https://imeta-video.example/poster.jpg".to_string()),
            Some("LEHV6nWB2yk8".to_string()),
            Some("1QcSHQRnh493".to_string()),
        );
        let fields = peek_imeta_fields_for(url).expect("imeta fields");
        assert!(fields.contains(&"m video/mp4".to_string()));
        assert!(fields.contains(&"dim 1080x1920".to_string()));
        assert!(fields.contains(&"duration 14.5".to_string()));
        assert!(fields.contains(&"image https://imeta-video.example/poster.jpg".to_string()));
        assert!(fields.contains(&"blurhash LEHV6nWB2yk8".to_string()));
        assert!(fields.contains(&"thumbhash 1QcSHQRnh493".to_string()));
        clear_attachments_except(url);
    }
}
