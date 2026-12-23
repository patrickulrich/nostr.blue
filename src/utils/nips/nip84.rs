//! NIP-84: Highlights (Kind 9802)
//!
//! Supports standard NIP-84 highlights (`a`, `e`, `r`, `p` roles, `context`, `comment`),
//! NIP-73 external content identifiers (`i`, `k`) for cross-translation scripture discovery,
//! NIP-32 highlight color labels (`L`/`l` in `nostr.blue/highlight-color`), and
//! combined multi-filter queries with full legacy URL compatibility.
#![cfg_attr(not(feature = "scripture"), allow(dead_code))]

use crate::stores::nostr_client;
use crate::utils::event::tag_value;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::{Nip19Event, ToBech32};
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

/// NIP-84 Highlights use Kind 9802
pub const KIND_HIGHLIGHT: u16 = 9802;

/// NIP-32 namespace for highlight ribbon colors.
pub const HIGHLIGHT_COLOR_NAMESPACE: &str = "nostr.blue/highlight-color";

/// Get the Kind for highlights (no built-in Kind::Highlight in SDK)
pub fn highlight_kind() -> Kind {
    Kind::Custom(KIND_HIGHLIGHT)
}

/// Curated semantic highlight ribbon colors with light & dark mode palettes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightColor {
    #[default]
    Gold,
    Emerald,
    Sky,
    Rose,
    Violet,
    Amber,
    Teal,
    Stone,
}

impl HighlightColor {
    pub const ALL: &'static [Self] = &[
        Self::Gold,
        Self::Emerald,
        Self::Sky,
        Self::Rose,
        Self::Violet,
        Self::Amber,
        Self::Teal,
        Self::Stone,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Gold => "gold",
            Self::Emerald => "emerald",
            Self::Sky => "sky",
            Self::Rose => "rose",
            Self::Violet => "violet",
            Self::Amber => "amber",
            Self::Teal => "teal",
            Self::Stone => "stone",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gold" | "yellow" | "cream" => Some(Self::Gold),
            "emerald" | "green" => Some(Self::Emerald),
            "sky" | "blue" => Some(Self::Sky),
            "rose" | "pink" | "red" | "magenta" => Some(Self::Rose),
            "violet" | "purple" => Some(Self::Violet),
            "amber" | "orange" => Some(Self::Amber),
            "teal" | "cyan" => Some(Self::Teal),
            "stone" | "gray" | "tan" => Some(Self::Stone),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gold => "Gold",
            Self::Emerald => "Emerald",
            Self::Sky => "Sky",
            Self::Rose => "Rose",
            Self::Violet => "Violet",
            Self::Amber => "Amber",
            Self::Teal => "Teal",
            Self::Stone => "Warm Stone",
        }
    }

    /// Background ribbon highlight class applied behind verses in the reader.
    pub fn ribbon_bg_class(self) -> &'static str {
        match self {
            Self::Gold => "bg-amber-200/60 dark:bg-amber-400/20",
            Self::Emerald => "bg-emerald-200/55 dark:bg-emerald-400/20",
            Self::Sky => "bg-sky-200/60 dark:bg-sky-400/20",
            Self::Rose => "bg-rose-200/55 dark:bg-rose-400/20",
            Self::Violet => "bg-violet-200/55 dark:bg-violet-400/20",
            Self::Amber => "bg-orange-200/60 dark:bg-orange-400/20",
            Self::Teal => "bg-teal-200/55 dark:bg-teal-400/20",
            Self::Stone => "bg-stone-200/70 dark:bg-stone-500/25",
        }
    }

    /// Left accent border class on HighlightCard / HighlightViewer.
    pub fn border_class(self) -> &'static str {
        match self {
            Self::Gold => "border-amber-400 dark:border-amber-400",
            Self::Emerald => "border-emerald-500 dark:border-emerald-400",
            Self::Sky => "border-sky-500 dark:border-sky-400",
            Self::Rose => "border-rose-500 dark:border-rose-400",
            Self::Violet => "border-violet-500 dark:border-violet-400",
            Self::Amber => "border-orange-500 dark:border-orange-400",
            Self::Teal => "border-teal-500 dark:border-teal-400",
            Self::Stone => "border-stone-400 dark:border-stone-400",
        }
    }

    /// Solid swatch dot class in color pickers and filters.
    pub fn swatch_class(self) -> &'static str {
        match self {
            Self::Gold => "bg-amber-400",
            Self::Emerald => "bg-emerald-500",
            Self::Sky => "bg-sky-500",
            Self::Rose => "bg-rose-500",
            Self::Violet => "bg-violet-500",
            Self::Amber => "bg-orange-500",
            Self::Teal => "bg-teal-500",
            Self::Stone => "bg-stone-400",
        }
    }

    /// Subtle badge background/text class.
    pub fn badge_class(self) -> &'static str {
        match self {
            Self::Gold => "bg-amber-500/15 text-amber-800 dark:text-amber-300",
            Self::Emerald => "bg-emerald-500/15 text-emerald-800 dark:text-emerald-300",
            Self::Sky => "bg-sky-500/15 text-sky-800 dark:text-sky-300",
            Self::Rose => "bg-rose-500/15 text-rose-800 dark:text-rose-300",
            Self::Violet => "bg-violet-500/15 text-violet-800 dark:text-violet-300",
            Self::Amber => "bg-orange-500/15 text-orange-800 dark:text-orange-300",
            Self::Teal => "bg-teal-500/15 text-teal-800 dark:text-teal-300",
            Self::Stone => "bg-stone-500/15 text-stone-700 dark:text-stone-300",
        }
    }
}

/// Curated reflection / feeling mood tags for scripture highlights.
pub const SCRIPTURE_MOOD_TAGS: &[(&str, &str)] = &[
    ("gratitude", "Gratitude"),
    ("hope", "Hope"),
    ("peace", "Peace"),
    ("prayer", "Prayer"),
    ("study", "Study"),
    ("comfort", "Comfort"),
    ("encouragement", "Encouragement"),
    ("question", "Question"),
];

/// Canonical scripture coordinates extracted from a NIP-84 highlight (via NIP-73
/// `i` tags, source `r` URL, or `context` reference).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptureHighlightRef {
    Bible {
        book: String,
        chapter: u32,
        verses: Vec<u32>,
        translation: Option<String>,
    },
    Quran {
        surah: u32,
        ayahs: Vec<u32>,
        edition: Option<String>,
    },
}

impl ScriptureHighlightRef {
    pub fn chapter_external_id(&self) -> String {
        match self {
            Self::Bible { book, chapter, .. } => bible_chapter_i_tag(book, *chapter),
            Self::Quran { surah, .. } => quran_surah_i_tag(*surah),
        }
    }

    pub fn first_verse(&self) -> Option<u32> {
        match self {
            Self::Bible { verses, .. } => verses.first().copied(),
            Self::Quran { ayahs, .. } => ayahs.first().copied(),
        }
    }

    pub fn contains_verse(&self, num: u32) -> bool {
        match self {
            Self::Bible { verses, .. } => verses.contains(&num),
            Self::Quran { ayahs, .. } => ayahs.contains(&num),
        }
    }

    pub fn is_bible(&self) -> bool {
        matches!(self, Self::Bible { .. })
    }

    pub fn is_quran(&self) -> bool {
        matches!(self, Self::Quran { .. })
    }
}

/// Canonical NIP-73 `i`-tag value for a Bible chapter (`bible:JHN:3`).
pub fn bible_chapter_i_tag(book: &str, chapter: u32) -> String {
    format!("bible:{}:{chapter}", book.trim().to_ascii_uppercase())
}

/// Canonical NIP-73 `i`-tag value for a single Bible verse (`bible:JHN:3:16`).
pub fn bible_verse_i_tag(book: &str, chapter: u32, verse: u32) -> String {
    format!(
        "bible:{}:{chapter}:{verse}",
        book.trim().to_ascii_uppercase()
    )
}

/// Canonical NIP-73 `i`-tag value for a Quran surah (`quran:2`).
pub fn quran_surah_i_tag(surah: u32) -> String {
    format!("quran:{surah}")
}

/// Canonical NIP-73 `i`-tag value for a single Quran ayah (`quran:2:255`).
pub fn quran_ayah_i_tag(surah: u32, ayah: u32) -> String {
    format!("quran:{surah}:{ayah}")
}

/// Build the full set of NIP-73 `i` tags for a Bible passage (chapter + up to
/// 8 individual verse tags so relays stay clean while exact verse lookups work).
pub fn build_bible_i_tags(book: &str, chapter: u32, verses: &[u32]) -> Vec<String> {
    let mut ids = vec![bible_chapter_i_tag(book, chapter)];
    let mut sorted = verses.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for v in sorted.into_iter().take(8) {
        ids.push(bible_verse_i_tag(book, chapter, v));
    }
    ids
}

/// Build the full set of NIP-73 `i` tags for a Quran passage (surah + up to 8 ayahs).
pub fn build_quran_i_tags(surah: u32, ayahs: &[u32]) -> Vec<String> {
    let mut ids = vec![quran_surah_i_tag(surah)];
    let mut sorted = ayahs.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for a in sorted.into_iter().take(8) {
        ids.push(quran_ayah_i_tag(surah, a));
    }
    ids
}

/// Parsed highlight from a Kind 9802 event
#[derive(Clone, Debug, PartialEq)]
pub struct Highlight {
    /// Original Nostr event
    pub event: NostrEvent,
    /// The highlighted text (from event content)
    pub content: String,
    /// Context tag - surrounding text or reference (e.g., "John 3:16 (BSB)")
    pub context: Option<String>,
    /// Comment tag - user's commentary/reflection on the highlight
    pub comment: Option<String>,
    /// Parsed source from a/e/r tags
    pub source: HighlightSource,
    /// Attributed authors from `p` tags with `"author"` role (NIP-84)
    pub authors: Vec<String>,
    /// Attributed editors from `p` tags with `"editor"` role (NIP-84)
    pub editors: Vec<String>,
    /// Primary NIP-73 external content identifier (`i` tag)
    pub external_id: Option<String>,
    /// All NIP-73 external content identifiers (`i` tags)
    pub external_ids: Vec<String>,
    /// Optional NIP-73 external content kind (`k` tag, e.g. `"bible"`, `"quran"`)
    pub external_kind: Option<String>,
    /// Optional NIP-32 highlight ribbon color
    pub color: Option<HighlightColor>,
    /// Normalized lowercase hashtags (`t` tags)
    pub hashtags: Vec<String>,
    /// Resolved scripture coordinates when this highlight references Bible or Quran
    pub scripture_ref: Option<ScriptureHighlightRef>,
    /// Author's pubkey (hex)
    pub pubkey: String,
    /// Created timestamp (unix seconds)
    pub created_at: u64,
}

/// Source of the highlighted content
#[derive(Clone, Debug, PartialEq)]
pub enum HighlightSource {
    /// Nostr article reference (from "a" tag) - format: "kind:pubkey:identifier"
    Article {
        coordinate: String,
        relay_hint: Option<String>,
    },
    /// Nostr event reference (from "e" tag)
    Event {
        event_id: String,
        relay_hint: Option<String>,
    },
    /// URL reference (from "r" tag)
    Url(String),
    /// No source specified
    Unknown,
}

impl HighlightSource {
    /// Returns the URL if this is a URL source
    pub fn as_url(&self) -> Option<&str> {
        match self {
            HighlightSource::Url(url) => Some(url),
            _ => None,
        }
    }
}

/// Parse a Kind 9802 event into a Highlight struct, verifying its Schnorr signature.
///
/// For events already verified at relay/SDK ingress (such as inside UI cards),
/// prefer [`parse_highlight_trusted`] to avoid re-running cryptographic verification
/// on every component render.
pub fn parse_highlight(event: &NostrEvent) -> Option<Highlight> {
    if event.kind.as_u16() != KIND_HIGHLIGHT {
        return None;
    }
    if event.verify().is_err() {
        log::warn!("Invalid highlight event signature: {}", event.id);
        return None;
    }
    parse_highlight_inner(event)
}

/// Parse a Kind 9802 event whose signature was already verified by `nostr-sdk` at ingress.
pub fn parse_highlight_trusted(event: &NostrEvent) -> Option<Highlight> {
    if event.kind.as_u16() != KIND_HIGHLIGHT {
        return None;
    }
    parse_highlight_inner(event)
}

fn parse_highlight_inner(event: &NostrEvent) -> Option<Highlight> {
    let content = event.content.clone();
    let context = tag_value(event, "context");
    let comment = tag_value(event, "comment");
    let source = parse_highlight_source(event);
    let (authors, editors) = parse_highlight_roles(event);
    let external_ids = collect_tag_values(event, "i");
    let external_id = external_ids.first().cloned();
    let external_kind = tag_value(event, "k");
    let color = parse_highlight_color(event);
    let hashtags: Vec<String> = collect_tag_values(event, "t")
        .into_iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let scripture_ref = parse_scripture_ref_parts(
        &external_ids,
        source.as_url(),
        context.as_deref(),
        &hashtags,
    );
    Some(Highlight {
        event: event.clone(),
        content,
        context,
        comment,
        source,
        authors,
        editors,
        external_id,
        external_ids,
        external_kind,
        color,
        hashtags,
        scripture_ref,
        pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
    })
}

/// Classify a highlight into its discovery source bucket for `/highlights` filter pills.
pub fn source_bucket(h: &Highlight) -> nostrblue_protocol::nip84_display::HighlightSourceBucket {
    use nostrblue_protocol::nip84_display::{HighlightSourceBucket, Nip73ExternalWork};
    if is_bible_highlight(h) || is_quran_highlight(h) {
        return HighlightSourceBucket::Scripture;
    }
    match &h.source {
        HighlightSource::Article { coordinate, .. } => {
            let kind = coordinate
                .split(':')
                .next()
                .and_then(|k| k.parse::<u16>().ok());
            match kind {
                Some(30818 | 30040 | 30041) => HighlightSourceBucket::WikiAndBooks,
                _ => HighlightSourceBucket::Articles,
            }
        }
        HighlightSource::Event { .. } => HighlightSourceBucket::Notes,
        HighlightSource::Url(_) => HighlightSourceBucket::Web,
        HighlightSource::Unknown => {
            for ext in &h.external_ids {
                match Nip73ExternalWork::parse(ext) {
                    Some(Nip73ExternalWork::Book { .. } | Nip73ExternalWork::Paper { .. }) => {
                        return HighlightSourceBucket::WikiAndBooks;
                    }
                    Some(Nip73ExternalWork::Url { .. }) => {
                        return HighlightSourceBucket::Web;
                    }
                    _ => {}
                }
            }
            HighlightSourceBucket::Notes
        }
    }
}

/// Stable canonical source key for grouping multiple highlights from the same source.
pub fn canonical_source_key(h: &Highlight) -> Option<String> {
    if let Some(ref sref) = h.scripture_ref {
        return Some(format!("scripture:{}", sref.chapter_external_id()));
    }
    match &h.source {
        HighlightSource::Article { coordinate, .. } => Some(format!("a:{coordinate}")),
        HighlightSource::Event { event_id, .. } => Some(format!("e:{event_id}")),
        HighlightSource::Url(url) => {
            let clean = nostrblue_protocol::nip84_display::clean_tracking_params(url);
            if clean.is_empty() {
                None
            } else {
                Some(format!("url:{clean}"))
            }
        }
        HighlightSource::Unknown => h.external_id.as_ref().map(|i| format!("i:{i}")),
    }
}

fn collect_tag_values(event: &NostrEvent, name: &str) -> Vec<String> {
    let mut vals = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some(name)
            && let Some(val) = slice.get(1).filter(|s| !s.is_empty())
        {
            vals.push(val.clone());
        }
    }
    vals
}

fn parse_highlight_color(event: &NostrEvent) -> Option<HighlightColor> {
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("l") {
            let ns = slice.get(2).map(String::as_str);
            if ns == Some(HIGHLIGHT_COLOR_NAMESPACE)
                && let Some(val) = slice.get(1)
                && let Some(color) = HighlightColor::from_id(val)
            {
                return Some(color);
            }
        }
    }
    None
}

/// Parse verse list from a reference string like `"John 3:16-18 (BSB)"` or `"John 3:16,18-19 (BSB)"`.
pub fn parse_verses_from_context(reference: &str) -> Vec<u32> {
    let Some(after_colon) = reference.split(':').nth(1) else {
        return Vec::new();
    };
    let verse_part = after_colon.split([' ', '(']).next().unwrap_or("").trim();
    let mut verses = Vec::new();
    for segment in verse_part.split(',') {
        let seg = segment.trim();
        if let Some((start_s, end_s)) = seg.split_once('-') {
            if let (Ok(start), Ok(end)) = (start_s.trim().parse::<u32>(), end_s.trim().parse::<u32>())
                && start > 0
                && end >= start
                && end.saturating_sub(start) <= 200
            {
                for v in start..=end {
                    verses.push(v);
                }
            }
        } else if let Ok(v) = seg.parse::<u32>()
            && v > 0
        {
            verses.push(v);
        }
    }
    verses.sort_unstable();
    verses.dedup();
    verses
}

fn extract_translation_from_context(reference: &str) -> Option<String> {
    let open = reference.rfind('(')?;
    let close = reference.rfind(')')?;
    if close > open + 1 {
        let inner = reference[open + 1..close].trim();
        if !inner.is_empty() {
            return Some(inner.to_string());
        }
    }
    None
}

fn parse_query_u32(url: &str, key: &str) -> Option<u32> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return v.parse::<u32>().ok();
        }
    }
    None
}

/// Resolve scripture coordinates from `i` tags, `r` source URL, and `context`.
fn parse_scripture_ref_parts(
    external_ids: &[String],
    source_url: Option<&str>,
    context: Option<&str>,
    hashtags: &[String],
) -> Option<ScriptureHighlightRef> {
    let mut bible_book: Option<String> = None;
    let mut bible_chapter: Option<u32> = None;
    let mut bible_verses: Vec<u32> = Vec::new();
    let mut bible_translation: Option<String> = None;

    let mut quran_surah: Option<u32> = None;
    let mut quran_ayahs: Vec<u32> = Vec::new();
    let mut quran_edition: Option<String> = None;

    // 1. Canonical NIP-73 `i` tags
    for id in external_ids {
        let parts: Vec<&str> = id.split(':').collect();
        match parts.as_slice() {
            ["bible", book, ch] => {
                if let Ok(c) = ch.parse::<u32>() {
                    bible_book = Some(book.to_ascii_uppercase());
                    bible_chapter = Some(c);
                }
            }
            ["bible", book, ch, v] => {
                if let (Ok(c), Ok(vn)) = (ch.parse::<u32>(), v.parse::<u32>()) {
                    bible_book = Some(book.to_ascii_uppercase());
                    bible_chapter = Some(c);
                    if !bible_verses.contains(&vn) {
                        bible_verses.push(vn);
                    }
                }
            }
            ["quran", s] => {
                if let Ok(sn) = s.parse::<u32>() {
                    quran_surah = Some(sn);
                }
            }
            ["quran", s, a] => {
                if let (Ok(sn), Ok(an)) = (s.parse::<u32>(), a.parse::<u32>()) {
                    quran_surah = Some(sn);
                    if !quran_ayahs.contains(&an) {
                        quran_ayahs.push(an);
                    }
                }
            }
            _ => {}
        }
    }

    // 2. Source URL (`https://nostr.blue/faith/bible/{t}/{book}/{ch}?verse=V` or legacy `/bible/{t}/{book}/{ch}` or `/faith/quran/{s}?ayah=A` or `/quran/{s}/{a}`)
    if let Some(url) = source_url {
        let base_url = url.split('?').next().unwrap_or(url).trim_end_matches('/');
        if let Some(rest) = base_url
            .split_once("/faith/bible/")
            .or_else(|| base_url.split_once("/bible/"))
            .map(|(_, r)| r)
        {
            let segs: Vec<&str> = rest.split('/').collect();
            if segs.len() >= 3
                && let Ok(ch) = segs[2].parse::<u32>()
            {
                let t = urlencoding::decode(segs[0])
                    .map(|s| s.into_owned())
                    .unwrap_or_else(|_| segs[0].to_string());
                let b = urlencoding::decode(segs[1])
                    .map(|s| s.into_owned())
                    .unwrap_or_else(|_| segs[1].to_string());
                if bible_translation.is_none() && !t.is_empty() {
                    bible_translation = Some(t);
                }
                if bible_book.is_none() && !b.is_empty() {
                    bible_book = Some(b.to_ascii_uppercase());
                }
                if bible_chapter.is_none() {
                    bible_chapter = Some(ch);
                }
                if let Some(v) = parse_query_u32(url, "verse")
                    && !bible_verses.contains(&v)
                {
                    bible_verses.push(v);
                }
            }
        } else if let Some(rest) = base_url
            .split_once("/faith/quran/")
            .or_else(|| base_url.split_once("/quran/"))
            .map(|(_, r)| r)
        {
            let segs: Vec<&str> = rest.split('/').collect();
            if let Some(s_str) = segs.first()
                && let Ok(sn) = s_str.parse::<u32>()
            {
                if quran_surah.is_none() {
                    quran_surah = Some(sn);
                }
                if let Some(a_str) = segs.get(1)
                    && let Ok(an) = a_str.parse::<u32>()
                    && !quran_ayahs.contains(&an)
                {
                    quran_ayahs.push(an);
                }
                if let Some(a) = parse_query_u32(url, "ayah")
                    && !quran_ayahs.contains(&a)
                {
                    quran_ayahs.push(a);
                }
            }
        }
    }

    // 3. Enrich verses & translation from `context`
    if let Some(ctx) = context {
        if bible_book.is_some() {
            if bible_verses.is_empty() {
                bible_verses = parse_verses_from_context(ctx);
            }
            if bible_translation.is_none() {
                bible_translation = extract_translation_from_context(ctx);
            }
        } else if quran_surah.is_some() {
            if quran_ayahs.is_empty() {
                let parsed = parse_verses_from_context(ctx);
                if !parsed.is_empty() {
                    quran_ayahs = parsed;
                } else if let Some(tok) = ctx.split_whitespace().nth(1)
                    && let Ok(a) = tok.parse::<u32>()
                {
                    quran_ayahs.push(a);
                }
            }
            if quran_edition.is_none() {
                quran_edition = extract_translation_from_context(ctx);
            }
        } else if hashtags.iter().any(|t| t == "bible") {
            // Fallback: try natural reference parsing from context (e.g. from external clients)
            let stripped = ctx.split('(').next().unwrap_or(ctx).trim();
            if let Some(parsed) = nostrblue_services_api::scripture_ref::parse_bible_reference(stripped) {
                bible_book = Some(parsed.book_id.to_string());
                bible_chapter = Some(parsed.chapter);
                if let Some(v) = parsed.verse {
                    let end = parsed.end_verse.unwrap_or(v);
                    for n in v..=end.min(v + 50) {
                        bible_verses.push(n);
                    }
                }
                bible_translation = extract_translation_from_context(ctx);
            }
        }
    }

    if let (Some(book), Some(chapter)) = (bible_book, bible_chapter) {
        bible_verses.sort_unstable();
        bible_verses.dedup();
        return Some(ScriptureHighlightRef::Bible {
            book,
            chapter,
            verses: bible_verses,
            translation: bible_translation,
        });
    }

    if let Some(surah) = quran_surah {
        quran_ayahs.sort_unstable();
        quran_ayahs.dedup();
        return Some(ScriptureHighlightRef::Quran {
            surah,
            ayahs: quran_ayahs,
            edition: quran_edition,
        });
    }

    None
}

/// Extract attributed `author` and `editor` pubkeys from NIP-84 `p` tags.
fn parse_highlight_roles(event: &NostrEvent) -> (Vec<String>, Vec<String>) {
    let mut authors = Vec::new();
    let mut editors = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("p") {
            continue;
        }
        let Some(pk) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        let role = slice
            .get(3)
            .map(String::as_str)
            .or_else(|| slice.get(2).map(String::as_str).filter(|s| *s == "author" || *s == "editor"));
        match role {
            Some("author") if !authors.contains(pk) => authors.push(pk.clone()),
            Some("editor") if !editors.contains(pk) => editors.push(pk.clone()),
            _ => {}
        }
    }
    (authors, editors)
}

/// Extract source reference from highlight event tags per NIP-84.
fn parse_highlight_source(event: &NostrEvent) -> HighlightSource {
    let clean_relay_hint = |slot2: Option<&String>| -> Option<String> {
        slot2
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "source" && *s != "mention")
            .map(str::to_string)
    };

    let mut fallback_a: Option<HighlightSource> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("a") {
            continue;
        }
        let Some(coord) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        if slice.iter().skip(2).any(|s| s == "mention") {
            continue;
        }
        let candidate = HighlightSource::Article {
            coordinate: coord.clone(),
            relay_hint: clean_relay_hint(slice.get(2)),
        };
        if slice.iter().skip(2).any(|s| s == "source") {
            return candidate;
        }
        if fallback_a.is_none() {
            fallback_a = Some(candidate);
        }
    }
    if let Some(src) = fallback_a {
        return src;
    }

    let mut fallback_e: Option<HighlightSource> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("e") {
            continue;
        }
        let Some(id) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        if slice.iter().skip(2).any(|s| s == "mention") {
            continue;
        }
        let candidate = HighlightSource::Event {
            event_id: id.clone(),
            relay_hint: clean_relay_hint(slice.get(2)),
        };
        if slice.iter().skip(2).any(|s| s == "source") {
            return candidate;
        }
        if fallback_e.is_none() {
            fallback_e = Some(candidate);
        }
    }
    if let Some(src) = fallback_e {
        return src;
    }

    let mut fallback_r: Option<HighlightSource> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("r") {
            continue;
        }
        let Some(url) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        if slice.get(2).map(|s| s.as_str()) == Some("mention") {
            continue;
        }
        if slice.iter().skip(2).any(|s| s == "source") {
            return HighlightSource::Url(url.clone());
        }
        if fallback_r.is_none() {
            fallback_r = Some(HighlightSource::Url(url.clone()));
        }
    }
    if let Some(src) = fallback_r {
        return src;
    }

    HighlightSource::Unknown
}

/// Check if event has a specific hashtag (case-insensitive)
pub fn has_hashtag(event: &NostrEvent, hashtag: &str) -> bool {
    event.tags.iter().any(|tag| {
        let slice = tag.as_slice();
        slice.first().map(|s| s.as_str()) == Some("t")
            && slice
                .get(1)
                .map(|s| s.eq_ignore_ascii_case(hashtag))
                .unwrap_or(false)
    })
}

/// Fetch NIP-84 highlights referencing an addressable article (`a` tag) and optional event ID (`e` tag).
pub async fn fetch_highlights_for_article(
    coordinate: &str,
    event_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filters = Vec::new();
    if let Ok(a_tag) = SingleLetterTag::from_char('a') {
        filters.push(
            Filter::new()
                .kind(highlight_kind())
                .custom_tag(a_tag, coordinate)
                .limit(limit),
        );
    }
    if let Some(eid_hex) = event_id
        && let Ok(eid) = EventId::from_hex(eid_hex)
    {
        filters.push(Filter::new().kind(highlight_kind()).event(eid).limit(limit));
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch article highlights: {}", e))?;
    let mut seen = std::collections::HashSet::new();
    let mut highlights: Vec<Highlight> = events
        .iter()
        .filter(|e| seen.insert(e.id))
        .filter_map(parse_highlight)
        .collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Build spec-compliant NIP-84 tags for a highlight on a NIP-23 article,
/// including `a` coordinate, `p` author attribution (`"author"` role),
/// optional `context`, `comment`, NIP-32 ribbon color, hashtags, and `alt`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_article_highlight_tags(
    coordinate: &str,
    author_pubkey: &str,
    context: Option<&str>,
    comment: Option<&str>,
    color: Option<HighlightColor>,
    hashtags: Vec<String>,
    relay_hint: Option<String>,
) -> Result<Vec<Tag>, String> {
    let mut tags = build_rich_highlight_tags(&RichHighlightParams {
        content: "",
        source: HighlightSource::Article {
            coordinate: coordinate.to_string(),
            relay_hint,
        },
        context,
        comment,
        hashtags,
        external_ids: Vec::new(),
        external_kind: None,
        color,
        alt: Some("Highlight from long-form article"),
    })?;
    if !author_pubkey.trim().is_empty() {
        tags.push(
            Tag::parse(["p", author_pubkey.trim(), "", "author"]).map_err(|e| e.to_string())?,
        );
    }
    Ok(tags)
}

/// Create and publish a public NIP-84 highlight (`Kind 9802`) referencing a NIP-23 article.
#[allow(clippy::too_many_arguments)]
pub async fn create_article_highlight(
    content: &str,
    coordinate: &str,
    author_pubkey: &str,
    context: Option<&str>,
    comment: Option<&str>,
    color: Option<HighlightColor>,
    hashtags: Vec<String>,
    relay_hint: Option<String>,
) -> Result<NostrEvent, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer attached - please sign in".to_string());
    }
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("Highlight text cannot be empty".to_string());
    }
    nostr_client::ensure_relays_ready(&client).await;
    let tags = build_article_highlight_tags(
        coordinate,
        author_pubkey,
        context,
        comment,
        color,
        hashtags,
        relay_hint,
    )?;
    let builder = EventBuilder::new(highlight_kind(), trimmed).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("highlight".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign highlight: {}", e))?;
    Ok(event)
}

/// Fetch highlights by a specific user
pub async fn fetch_user_highlights(pubkey: &PublicKey) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let filter = Filter::new()
        .author(*pubkey)
        .kind(highlight_kind())
        .limit(200);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Fetch highlights for a specific URL (r tag)
#[allow(dead_code)]
pub async fn fetch_highlights_by_url(url: &str) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let filter = Filter::new()
        .kind(highlight_kind())
        .reference(url)
        .limit(100);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Fetch highlights matching any NIP-73 `i` tag OR any legacy `r` URL in one
/// combined multi-filter relay REQ (enables cross-translation scripture discovery
/// with full backwards compatibility for existing `r`-tag highlights).
pub async fn fetch_highlights_by_external_ids_and_urls(
    external_ids: &[String],
    urls: &[String],
    limit: usize,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filters = Vec::new();
    if !external_ids.is_empty()
        && let Ok(i_tag) = SingleLetterTag::from_char('i')
    {
        filters.push(
            Filter::new()
                .kind(highlight_kind())
                .custom_tags(i_tag, external_ids.iter().cloned())
                .limit(limit),
        );
    }
    if !urls.is_empty() {
        filters.push(
            Filter::new()
                .kind(highlight_kind())
                .references(urls.iter().cloned())
                .limit(limit),
        );
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Fetch scripture highlights for a community feed (scoped by tradition tags,
/// optional follow authors, optional topic hashtag, and pagination cursor).
pub async fn fetch_scripture_highlights_feed(
    tradition_tags: &[&str],
    authors: Option<Vec<PublicKey>>,
    topic_tag: Option<&str>,
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;

    let mut filter = Filter::new().kind(highlight_kind()).limit(limit);
    if let Some(topic) = topic_tag.filter(|s| !s.trim().is_empty()) {
        filter = filter.hashtag(topic.trim().to_ascii_lowercase());
    } else if !tradition_tags.is_empty() {
        filter = filter.hashtags(tradition_tags.iter().map(|s| s.to_ascii_lowercase()));
    }
    if let Some(ref pks) = authors {
        filter = filter.authors(pks.clone());
    }
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from_secs(ts));
    }

    let events = if authors.is_some() {
        let relays = client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
            .await;
        let connected_urls: Vec<nostr::types::url::RelayUrl> = relays
            .iter()
            .filter(|(_, r)| r.status() == nostr_sdk::relay::RelayStatus::Connected)
            .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
            .collect();
        if connected_urls.is_empty() {
            nostr_client::fetch_with_client(
                &client,
                nostr_client::FetchTarget::Auto(vec![filter]),
                nostr_client::FetchProfile::Std,
            )
            .await
        } else {
            let targets: Vec<_> = connected_urls
                .into_iter()
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            nostr_client::fetch_with_client(
                &client,
                nostr_client::FetchTarget::Targeted(targets),
                nostr_client::FetchProfile::Std,
            )
            .await
        }
    } else {
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![filter]),
            nostr_client::FetchProfile::Std,
        )
        .await
    }
    .map_err(|e| format!("Failed to fetch scripture highlights: {}", e))?;

    let mut highlights: Vec<Highlight> = events
        .iter()
        .filter_map(parse_highlight)
        .filter(|h| {
            // If filtering by topic_tag alongside tradition_tags, verify tradition matches client-side.
            if topic_tag.is_some() && !tradition_tags.is_empty() {
                tradition_tags.iter().any(|trad| match *trad {
                    "bible" => is_bible_highlight(h),
                    "quran" => is_quran_highlight(h),
                    other => h.hashtags.iter().any(|t| t == other),
                })
            } else {
                true
            }
        })
        .collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Fetch highlights by authors (for Following feed)
pub async fn fetch_highlights_by_authors(
    authors: Vec<PublicKey>,
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    if authors.is_empty() {
        return Ok(Vec::new());
    }
    let mut filter = Filter::new()
        .authors(authors)
        .kind(highlight_kind())
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from_secs(ts));
    }
    let events = nostr_client::fetch_events_db_merge(filter, std::time::Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Fetch paginated highlights authored by a single user (`Mine` scope).
pub async fn fetch_my_highlights(
    pubkey: PublicKey,
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    fetch_highlights_by_authors(vec![pubkey], limit, until).await
}

/// Fetch sibling community highlights sharing the same source across all NIP-84 source types
/// (`#a` articles/wikis/publications, `#e` events, cleaned `#r` URLs, or `#i` NIP-73 external IDs).
pub async fn fetch_highlights_for_source(
    source: &HighlightSource,
    external_ids: &[String],
    limit: usize,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filters = Vec::new();
    match source {
        HighlightSource::Article { coordinate, .. } => {
            if let Ok(a_tag) = SingleLetterTag::from_char('a') {
                filters.push(
                    Filter::new()
                        .kind(highlight_kind())
                        .custom_tag(a_tag, coordinate.clone())
                        .limit(limit),
                );
            }
        }
        HighlightSource::Event { event_id, .. } => {
            if let Ok(eid) = EventId::from_hex(event_id) {
                filters.push(Filter::new().kind(highlight_kind()).event(eid).limit(limit));
            }
        }
        HighlightSource::Url(url) => {
            let mut urls = vec![url.clone()];
            let cleaned = nostrblue_protocol::nip84_display::clean_tracking_params(url);
            if !cleaned.is_empty() && !urls.contains(&cleaned) {
                urls.push(cleaned);
            }
            filters.push(
                Filter::new()
                    .kind(highlight_kind())
                    .references(urls)
                    .limit(limit),
            );
        }
        HighlightSource::Unknown => {}
    }
    if !external_ids.is_empty()
        && let Ok(i_tag) = SingleLetterTag::from_char('i')
    {
        filters.push(
            Filter::new()
                .kind(highlight_kind())
                .custom_tags(i_tag, external_ids.iter().cloned())
                .limit(limit),
        );
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(filters),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch source highlights: {}", e))?;
    let mut seen = std::collections::HashSet::new();
    let mut highlights: Vec<Highlight> = events
        .iter()
        .filter(|e| seen.insert(e.id))
        .filter_map(parse_highlight_trusted)
        .collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Create and publish a standalone NIP-84 highlight from `/highlights/new`, supporting
/// optional attributed author pubkeys (`p` role `"author"`) and extra publish-option tags.
pub async fn create_standalone_highlight(
    params: RichHighlightParams<'_>,
    attributed_authors: &[String],
    extra_tags: Vec<Tag>,
) -> Result<NostrEvent, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer attached - please sign in".to_string());
    }
    let trimmed = params.content.trim();
    if trimmed.is_empty() {
        return Err("Highlight passage cannot be empty".to_string());
    }
    nostr_client::ensure_relays_ready(&client).await;
    let mut tags = build_rich_highlight_tags(&params)?;
    for pk in attributed_authors {
        let clean = pk.trim();
        if !clean.is_empty() {
            tags.push(Tag::parse(["p", clean, "", "author"]).map_err(|e| e.to_string())?);
        }
    }
    tags.extend(extra_tags);
    let builder = EventBuilder::new(highlight_kind(), trimmed).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("highlight".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign highlight: {}", e))?;
    Ok(event)
}

/// Fetch global highlights (discovery feed)
pub async fn fetch_global_highlights(
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filter = Filter::new().kind(highlight_kind()).limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from_secs(ts));
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}

/// Rich creation parameters for a NIP-84 highlight event.
#[derive(Clone, Debug)]
pub struct RichHighlightParams<'a> {
    pub content: &'a str,
    pub source: HighlightSource,
    pub context: Option<&'a str>,
    pub comment: Option<&'a str>,
    pub hashtags: Vec<String>,
    pub external_ids: Vec<String>,
    pub external_kind: Option<&'a str>,
    pub color: Option<HighlightColor>,
    pub alt: Option<&'a str>,
}

/// Build spec-compliant NIP-84 tags (plus optional NIP-73 `i`/`k`, NIP-32 color, NIP-31 `alt`).
pub(crate) fn build_rich_highlight_tags(params: &RichHighlightParams<'_>) -> Result<Vec<Tag>, String> {
    let mut tags = Vec::new();
    match &params.source {
        HighlightSource::Article {
            coordinate,
            relay_hint,
        } => {
            let mut tag_parts = vec!["a".to_string(), coordinate.clone()];
            if let Some(relay) = relay_hint.as_deref().filter(|s| !s.is_empty()) {
                tag_parts.push(relay.to_string());
            }
            tags.push(Tag::parse(&tag_parts).map_err(|e| e.to_string())?);
        }
        HighlightSource::Event {
            event_id,
            relay_hint,
        } => {
            let mut tag_parts = vec!["e".to_string(), event_id.clone()];
            if let Some(relay) = relay_hint.as_deref().filter(|s| !s.is_empty()) {
                tag_parts.push(relay.to_string());
            }
            tags.push(Tag::parse(&tag_parts).map_err(|e| e.to_string())?);
        }
        HighlightSource::Url(url) => {
            tags.push(Tag::custom('r', vec![url.as_str(), "source"]));
        }
        HighlightSource::Unknown => {}
    }
    for ext_id in &params.external_ids {
        let trimmed = ext_id.trim();
        if !trimmed.is_empty() {
            tags.push(Tag::custom('i', vec![trimmed.to_string()]));
        }
    }
    if let Some(k) = params.external_kind.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom('k', vec![k.to_string()]));
    }
    if let Some(ctx) = params.context
        && !ctx.trim().is_empty()
    {
        tags.push(Tag::custom("context", [ctx.trim().to_string()]));
    }
    if let Some(cmt) = params.comment
        && !cmt.trim().is_empty()
    {
        tags.push(Tag::custom("comment", [cmt.trim().to_string()]));
    }
    if let Some(color) = params.color {
        tags.push(Tag::custom('L', vec![HIGHLIGHT_COLOR_NAMESPACE.to_string()]));
        tags.push(Tag::custom(
            'l',
            vec![color.id().to_string(), HIGHLIGHT_COLOR_NAMESPACE.to_string()],
        ));
    }
    let mut seen_tags = std::collections::HashSet::new();
    for hashtag in &params.hashtags {
        let norm = hashtag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !norm.is_empty() && seen_tags.insert(norm.clone()) {
            tags.push(Tag::hashtag(norm));
        }
    }
    if let Some(alt) = params.alt.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("alt", [alt.to_string()]));
    }
    Ok(tags)
}

/// Build basic NIP-84 tags (backwards-compatible helper).
#[allow(dead_code)]
pub(crate) fn build_highlight_tags(
    source: &HighlightSource,
    context: Option<&str>,
    comment: Option<&str>,
    hashtags: &[&str],
) -> Result<Vec<Tag>, String> {
    build_rich_highlight_tags(&RichHighlightParams {
        content: "",
        source: source.clone(),
        context,
        comment,
        hashtags: hashtags.iter().map(|s| (*s).to_string()).collect(),
        external_ids: Vec::new(),
        external_kind: None,
        color: None,
        alt: None,
    })
}

/// Create and publish a rich NIP-84 highlight event, returning the signed event.
pub async fn create_rich_highlight(params: RichHighlightParams<'_>) -> Result<NostrEvent, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer attached - please sign in".to_string());
    }
    nostr_client::ensure_relays_ready(&client).await;
    let tags = build_rich_highlight_tags(&params)?;
    let builder = EventBuilder::new(highlight_kind(), params.content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("highlight".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    Ok(event)
}

/// Publish an optional Kind 1 quote note sharing a freshly created highlight to
/// the user's Home feed (embeds `nostr:nevent1...` + NIP-18 `q` tag).
pub async fn publish_highlight_quote_note(
    highlight_event: &NostrEvent,
    comment: Option<&str>,
    hashtags: &[String],
) -> Result<EventId, String> {
    if !nostr_client::has_signer() {
        return Err("No signer attached - please sign in".to_string());
    }
    let nevent = Nip19Event::new(highlight_event.id)
        .author(highlight_event.pubkey)
        .kind(highlight_event.kind)
        .to_bech32()
        .map_err(|e| format!("Failed to encode nevent: {e}"))?;
    let body = match comment.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => format!("{text}\n\nnostr:{nevent}"),
        None => format!("nostr:{nevent}"),
    };
    let mut tags = vec![
        Tag::custom(
            'q',
            vec![
                highlight_event.id.to_hex(),
                String::new(),
                highlight_event.pubkey.to_hex(),
            ],
        ),
        Tag::public_key(highlight_event.pubkey),
    ];
    let mut seen = std::collections::HashSet::new();
    for h in hashtags {
        let norm = h.trim().trim_start_matches('#').to_ascii_lowercase();
        if !norm.is_empty() && seen.insert(norm.clone()) {
            tags.push(Tag::hashtag(norm));
        }
    }
    let builder = EventBuilder::new(Kind::TextNote, body).tags(tags);
    let note = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Note,
    )
    .await
    .map_err(|e| format!("Failed to publish quote note: {e}"))?;
    Ok(note.id)
}

/// Create and publish a highlight event (simple backwards-compatible entry point).
#[allow(dead_code)]
pub async fn create_highlight(
    content: &str,
    source: HighlightSource,
    context: Option<&str>,
    comment: Option<&str>,
    hashtags: Vec<&str>,
) -> Result<EventId, String> {
    let event = create_rich_highlight(RichHighlightParams {
        content,
        source,
        context,
        comment,
        hashtags: hashtags.into_iter().map(str::to_string).collect(),
        external_ids: Vec::new(),
        external_kind: None,
        color: None,
        alt: None,
    })
    .await?;
    Ok(event.id)
}

/// Check if a highlight is a Bible highlight
pub fn is_bible_highlight(highlight: &Highlight) -> bool {
    if highlight
        .scripture_ref
        .as_ref()
        .is_some_and(ScriptureHighlightRef::is_bible)
    {
        return true;
    }
    if highlight.external_kind.as_deref() == Some("bible") {
        return true;
    }
    let has_bible_tag = has_hashtag(&highlight.event, "bible");
    let has_bible_url = matches!(
        &highlight.source,
        HighlightSource::Url(url)
        if url.contains("nostr.blue/bible") || url.contains("nostr.blue/faith/bible")
    );
    has_bible_tag || has_bible_url
}

/// Filter highlights to only Bible highlights
pub fn filter_bible_highlights(highlights: Vec<Highlight>) -> Vec<Highlight> {
    highlights.into_iter().filter(is_bible_highlight).collect()
}

/// Check if a highlight is a Quran highlight
pub fn is_quran_highlight(highlight: &Highlight) -> bool {
    if highlight
        .scripture_ref
        .as_ref()
        .is_some_and(ScriptureHighlightRef::is_quran)
    {
        return true;
    }
    if highlight.external_kind.as_deref() == Some("quran") {
        return true;
    }
    let has_quran_tag = has_hashtag(&highlight.event, "quran");
    let has_quran_url = matches!(
        &highlight.source,
        HighlightSource::Url(url)
        if url.contains("nostr.blue/quran") || url.contains("nostr.blue/faith/quran")
    );
    has_quran_tag || has_quran_url
}

/// Filter highlights to only Quran highlights
pub fn filter_quran_highlights(highlights: Vec<Highlight>) -> Vec<Highlight> {
    highlights.into_iter().filter(is_quran_highlight).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn parses_standard_unmarked_nip84_sources_roles_and_i_tag() {
        let keys = Keys::generate();
        let author_pk = Keys::generate().public_key().to_hex();
        let editor_pk = Keys::generate().public_key().to_hex();
        let coord = format!("30023:{}:slug", author_pk);

        let ev = EventBuilder::new(highlight_kind(), "highlighted quote")
            .tags(vec![
                Tag::parse(["a", &coord, "wss://relay.example.com"]).unwrap(),
                Tag::parse(["p", &author_pk, "", "author"]).unwrap(),
                Tag::parse(["p", &editor_pk, "", "editor"]).unwrap(),
                Tag::parse(["i", "isbn:9780765382030"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        let h = parse_highlight(&ev).expect("valid highlight");
        assert_eq!(
            h.source,
            HighlightSource::Article {
                coordinate: coord,
                relay_hint: Some("wss://relay.example.com".to_string()),
            }
        );
        assert_eq!(h.authors, vec![author_pk]);
        assert_eq!(h.editors, vec![editor_pk]);
        assert_eq!(h.external_id.as_deref(), Some("isbn:9780765382030"));
    }

    #[test]
    fn parses_unmarked_r_tag_and_writes_clean_a_e_tags_without_source_in_relay_slot() {
        let keys = Keys::generate();
        let url_ev = EventBuilder::new(highlight_kind(), "web quote")
            .tag(Tag::parse(["r", "https://example.com/post"]).unwrap())
            .finalize(&keys)
            .unwrap();
        let parsed = parse_highlight(&url_ev).unwrap();
        assert_eq!(
            parsed.source,
            HighlightSource::Url("https://example.com/post".to_string())
        );

        let coord = format!("30023:{}:my-doc", keys.public_key().to_hex());
        let tags = build_highlight_tags(
            &HighlightSource::Article {
                coordinate: coord.clone(),
                relay_hint: None,
            },
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(tags[0].as_slice(), &["a", coord.as_str()]);

        let ev_id = EventId::from_byte_array([0x55; 32]).to_hex();
        let e_tags = build_highlight_tags(
            &HighlightSource::Event {
                event_id: ev_id.clone(),
                relay_hint: Some("wss://relay.example.com".to_string()),
            },
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(
            e_tags[0].as_slice(),
            &["e", ev_id.as_str(), "wss://relay.example.com"]
        );
    }

    #[test]
    fn rich_bible_highlight_round_trips_i_tags_color_and_scripture_ref() {
        let keys = Keys::generate();
        let tags = build_rich_highlight_tags(&RichHighlightParams {
            content: "For God so loved the world...",
            source: HighlightSource::Url("https://nostr.blue/faith/bible/BSB/JHN/3?verse=16".into()),
            context: Some("John 3:16-17 (BSB)"),
            comment: Some("Grace upon grace"),
            hashtags: vec!["faith".into(), "bible".into(), "hope".into()],
            external_ids: build_bible_i_tags("JHN", 3, &[16, 17]),
            external_kind: Some("bible"),
            color: Some(HighlightColor::Emerald),
            alt: Some("Bible highlight: John 3:16-17 (BSB)"),
        })
        .unwrap();
        let ev = EventBuilder::new(highlight_kind(), "For God so loved the world...")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let h = parse_highlight(&ev).unwrap();
        assert!(is_bible_highlight(&h));
        assert_eq!(h.color, Some(HighlightColor::Emerald));
        assert_eq!(h.external_kind.as_deref(), Some("bible"));
        assert_eq!(
            h.scripture_ref,
            Some(ScriptureHighlightRef::Bible {
                book: "JHN".to_string(),
                chapter: 3,
                verses: vec![16, 17],
                translation: Some("BSB".to_string()),
            })
        );
    }

    #[test]
    fn legacy_bible_and_quran_r_url_highlights_parse_into_scripture_ref() {
        let keys = Keys::generate();
        let legacy_bible = EventBuilder::new(highlight_kind(), "The Lord is my shepherd")
            .tags(vec![
                Tag::parse(["r", "https://nostr.blue/bible/KJV/PSA/23", "source"]).unwrap(),
                Tag::parse(["context", "Psalms 23:1-2 (KJV)"]).unwrap(),
                Tag::hashtag("bible"),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_b = parse_highlight(&legacy_bible).unwrap();
        assert_eq!(
            parsed_b.scripture_ref,
            Some(ScriptureHighlightRef::Bible {
                book: "PSA".to_string(),
                chapter: 23,
                verses: vec![1, 2],
                translation: Some("KJV".to_string()),
            })
        );

        let legacy_quran = EventBuilder::new(highlight_kind(), "Allah - there is no deity except Him")
            .tags(vec![
                Tag::parse(["r", "https://nostr.blue/quran/2/255", "source"]).unwrap(),
                Tag::parse(["context", "Al-Baqara 255 (en.asad)"]).unwrap(),
                Tag::hashtag("quran"),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_q = parse_highlight(&legacy_quran).unwrap();
        assert_eq!(
            parsed_q.scripture_ref,
            Some(ScriptureHighlightRef::Quran {
                surah: 2,
                ayahs: vec![255],
                edition: Some("en.asad".to_string()),
            })
        );
    }

    #[test]
    fn article_highlight_tags_include_coordinate_author_role_and_color() {
        let keys = Keys::generate();
        let author_pk = keys.public_key().to_hex();
        let coord = format!("30023:{author_pk}:sovereign-writing");
        let tags = build_article_highlight_tags(
            &coord,
            &author_pk,
            Some("Full surrounding paragraph context."),
            Some("Great point"),
            Some(HighlightColor::Sky),
            vec!["nostr".into()],
            None,
        )
        .unwrap();
        let ev = EventBuilder::new(highlight_kind(), "sovereign writing")
            .tags(tags)
            .finalize(&keys)
            .unwrap();
        let parsed = parse_highlight(&ev).unwrap();
        assert_eq!(
            parsed.source,
            HighlightSource::Article {
                coordinate: coord,
                relay_hint: None,
            }
        );
        assert_eq!(parsed.authors, vec![author_pk]);
        assert_eq!(parsed.color, Some(HighlightColor::Sky));
        assert_eq!(parsed.comment.as_deref(), Some("Great point"));
    }
}
