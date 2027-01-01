//! Bible API client for fetching translations, books, and chapters.
//!
//! Uses reqwest for cross-platform HTTP (works on web, desktop, and mobile).
pub use crate::bible_datasets::{
    active_verse_for_time_with_numbers, date_parts_from_unix_secs,
    days_since_epoch, fetch_audio_timings_by_link, fetch_chapter_audio_timings,
    fetch_chapter_entities, fetch_entity_detail, fetch_history_globe_chapter,
    fetch_interlinear_chapter, fetch_lexicon_entry, fetch_theographic_chapter,
    fetch_verse_categories, fetch_verse_category, fetch_verse_of_the_day_dataset,
    format_biblical_year, hash_verse_of_the_day_key, normalize_interlinear_strongs,
    normalize_strongs_id, pick_verse_of_the_day,
    resolve_api_url, start_time_for_verse, AudioTimingsResponse, CategorizedVerse,
    ChapterEntitiesData, ChapterEntitiesResponse, ChapterEntityEvent, ChapterEntityPerson,
    ChapterEntityPlace, DatasetEvent, DatasetPerson, DatasetPlace, DatasetSummary, EntityDetail,
    EntityRef, EntityVerseRef, InterlinearChapterData, InterlinearChapterResponse,
    InterlinearVerse, InterlinearWord, LexiconEntry, LexiconEntryResponse, LexiconSense,
    VerseCategoriesResponse, VerseCategoryDetail, VerseCategoryDetailResponse,
    VerseCategoryHoliday, VerseCategorySummary, VerseCategoryVerse, VerseOfTheDayDataset,
    VerseOfTheDayHoliday, VerseOfTheDayPick,
};
pub use crate::scripture_ref::{
    bible_book_display_name, lookup_bible_book, normalize_bible_book_id, parse_bible_reference,
    BibleBookMeta, ParsedBibleRef, CANONICAL_BIBLE_BOOKS,
};
use nostrblue_platform::http::{
    get_with_timeout, read_response_json_bounded, redirect_following_http_client,
    send_with_custom_timeout,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

/// Maximum response payload for translation / commentary / VOTD catalogs (8 MiB).
pub(crate) const MAX_CATALOG_BYTES: usize = 8 * 1024 * 1024;
/// Maximum response payload for single chapter, book list, or dataset item responses (4 MiB).
pub(crate) const MAX_CHAPTER_OR_DATASET_BYTES: usize = 4 * 1024 * 1024;
/// Maximum response payload for a full `complete.json` offline Bible bundle (32 MiB).
pub(crate) const MAX_COMPLETE_TRANSLATION_BYTES: usize = 32 * 1024 * 1024;
/// Dedicated download timeout for multi-MB `complete.json` bundles (120s).
pub(crate) const COMPLETE_TRANSLATION_TIMEOUT: Duration = Duration::from_secs(120);

/// Validate an HTTP response status code from the Bible API.
pub(crate) fn check_bible_http_status(
    status: reqwest::StatusCode,
    context: &str,
) -> Result<(), String> {
    if status.is_success() {
        Ok(())
    } else {
        Err(format!(
            "Bible API returned HTTP {} while {}",
            status.as_u16(),
            context
        ))
    }
}

/// Strictly validate a single URL path segment for Bible/Quran API routes.
/// Rejects empty strings, `.`, `..`, `/`, `\`, `?`, `#`, `%`, whitespace, and ASCII control chars.
pub(crate) fn validate_path_segment<'a>(segment: &'a str, label: &str) -> Result<&'a str, String> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains("..")
        || segment.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%')
        })
    {
        return Err(format!("Invalid {label} path segment"));
    }
    Ok(segment)
}

/// Fetch a JSON payload from the Bible API with strict origin pinning, status
/// validation, and a hard size ceiling.
pub(crate) async fn fetch_bible_json<T: serde::de::DeserializeOwned>(
    url: &str,
    context: &str,
    max_bytes: usize,
) -> Result<T, String> {
    let validated_url = validate_bible_api_url(url)
        .ok_or_else(|| format!("Refusing untrusted Bible API URL while {context}"))?;
    let response = get_with_timeout(&validated_url, context).await?;
    check_bible_http_status(response.status(), context)?;
    read_response_json_bounded(response, max_bytes)
        .await
        .map_err(|e| format!("Failed to parse ({context}): {e}"))
}

/// Structured license terms carried on translations in Free Use Bible API V1.16+.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranslationLicense {
    #[serde(default)]
    pub attribution: String,
    #[serde(default)]
    pub commercial_use: String,
    #[serde(default)]
    pub derivatives: String,
    #[serde(default)]
    pub copyleft: bool,
    #[serde(default)]
    pub public_domain: bool,
}

impl TranslationLicense {
    /// Whether creating derivative works (such as stylized verse cards or AI
    /// transformations) is permitted under this translation's license.
    pub fn allows_derivatives(&self) -> bool {
        self.public_domain || !self.derivatives.trim().eq_ignore_ascii_case("not-allowed")
    }

    /// Whether sending excerpts of this translation into AI chat/synthesis
    /// pipelines is permitted under this translation's license.
    pub fn allows_ai_context(&self) -> bool {
        self.allows_derivatives()
    }

    /// Whether generating graphical verse cards from this translation is permitted.
    pub fn allows_derivative_cards(&self) -> bool {
        self.allows_derivatives()
    }

    /// Whether attribution to the source translation is required when sharing/quoting.
    pub fn requires_attribution(&self) -> bool {
        !self.public_domain && self.attribution.trim().eq_ignore_ascii_case("required")
    }

    /// Whether derivative works must be shared under the same license (copyleft/SA).
    pub fn is_copyleft(&self) -> bool {
        !self.public_domain && self.copyleft
    }

    /// Format a concise attribution/share-alike notice when required by the license.
    pub fn attribution_notice(
        &self,
        translation_name: &str,
        license_url: Option<&str>,
    ) -> Option<String> {
        if !self.requires_attribution() && !self.is_copyleft() {
            return None;
        }
        let name = translation_name.trim();
        let mut notice = if name.is_empty() {
            "Licensed scripture text".to_string()
        } else {
            format!("Text: {name}")
        };
        if self.is_copyleft() {
            notice.push_str(" (Share-Alike)");
        }
        if let Some(url) = license_url.map(str::trim).filter(|u| !u.is_empty()) {
            notice.push_str(&format!(" — {url}"));
        }
        Some(notice)
    }
}

/// HelloAO Bible API base URL
const BIBLE_API_BASE: &str = "https://bible.helloao.org/api";
/// A Bible translation available in the API
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Translation {
    pub id: String,
    pub name: String,
    pub english_name: String,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub license_url: Option<String>,
    #[serde(default)]
    pub short_name: String,
    pub language: String,
    #[serde(default)]
    pub language_name: Option<String>,
    #[serde(default)]
    pub language_english_name: Option<String>,
    pub text_direction: String,
    pub available_formats: Vec<String>,
    pub list_of_books_api_link: String,
    pub number_of_books: u32,
    pub total_number_of_chapters: u32,
    pub total_number_of_verses: u32,
    #[serde(default)]
    pub number_of_apocryphal_books: Option<u32>,
    #[serde(default)]
    pub complete_translation_api_link: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub license: Option<TranslationLicense>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTranslation {
    id: String,
    name: String,
    english_name: String,
    #[serde(default)]
    website: Option<String>,
    #[serde(default)]
    license_url: Option<String>,
    #[serde(default)]
    short_name: Option<String>,
    language: String,
    #[serde(default)]
    language_name: Option<String>,
    #[serde(default)]
    language_english_name: Option<String>,
    text_direction: String,
    #[serde(default)]
    available_formats: Vec<String>,
    #[serde(default)]
    list_of_books_api_link: String,
    #[serde(default)]
    number_of_books: u32,
    #[serde(default)]
    total_number_of_chapters: u32,
    #[serde(default)]
    total_number_of_verses: u32,
    #[serde(default)]
    number_of_apocryphal_books: Option<u32>,
    #[serde(default)]
    complete_translation_api_link: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    license: Option<TranslationLicense>,
}

impl From<RawTranslation> for Translation {
    fn from(raw: RawTranslation) -> Self {
        let short_name = raw
            .short_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if !raw.id.trim().is_empty() {
                    raw.id.clone()
                } else {
                    raw.name.clone()
                }
            });
        Self {
            id: raw.id,
            name: raw.name,
            english_name: raw.english_name,
            website: raw.website,
            license_url: raw.license_url,
            short_name,
            language: raw.language,
            language_name: raw.language_name,
            language_english_name: raw.language_english_name,
            text_direction: raw.text_direction,
            available_formats: raw.available_formats,
            list_of_books_api_link: raw.list_of_books_api_link,
            number_of_books: raw.number_of_books,
            total_number_of_chapters: raw.total_number_of_chapters,
            total_number_of_verses: raw.total_number_of_verses,
            number_of_apocryphal_books: raw.number_of_apocryphal_books,
            complete_translation_api_link: raw.complete_translation_api_link,
            sha256: raw.sha256,
            license: raw.license,
        }
    }
}

impl<'de> Deserialize<'de> for Translation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        RawTranslation::deserialize(deserializer).map(Self::from)
    }
}

impl Translation {
    /// Non-empty display short name, falling back to `id` and then `name`.
    pub fn display_short_name(&self) -> &str {
        let s = self.short_name.trim();
        if !s.is_empty() {
            s
        } else if !self.id.trim().is_empty() {
            self.id.trim()
        } else {
            self.name.trim()
        }
    }

    /// Whether this translation's license permits derivative works (verse cards, etc.).
    pub fn allows_derivatives(&self) -> bool {
        self.license
            .as_ref()
            .is_none_or(TranslationLicense::allows_derivatives)
    }

    /// Whether this translation's license permits AI processing/context injection.
    pub fn allows_ai_processing(&self) -> bool {
        self.license
            .as_ref()
            .is_none_or(TranslationLicense::allows_ai_context)
    }

    /// Whether sharing excerpts requires attribution to this translation.
    pub fn requires_attribution(&self) -> bool {
        self.license
            .as_ref()
            .is_some_and(TranslationLicense::requires_attribution)
    }

    /// Required attribution/share-alike notice for sharing flows, if any.
    pub fn attribution_notice(&self) -> Option<String> {
        let name = if !self.name.trim().is_empty() {
            self.name.as_str()
        } else {
            self.display_short_name()
        };
        self.license
            .as_ref()?
            .attribution_notice(name, self.license_url.as_deref())
    }

    /// Concise UI notice summarizing license restrictions or attribution requirements.
    pub fn license_restriction_summary(&self) -> Option<String> {
        if !self.allows_derivatives() {
            let mut msg = format!(
                "{} does not permit derivative works (AI chat and verse cards disabled).",
                self.display_short_name()
            );
            if let Some(attr) = self.attribution_notice() {
                msg.push(' ');
                msg.push_str(&attr);
            }
            return Some(msg);
        }
        self.attribution_notice()
    }
}
/// Response wrapper for available translations
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvailableTranslationsResponse {
    pub translations: Vec<Translation>,
}
/// A book within a translation
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    pub id: String,
    pub name: String,
    pub common_name: String,
    #[serde(default)]
    pub title: Option<String>,
    pub order: u32,
    pub number_of_chapters: u32,
    pub first_chapter_number: u32,
    pub first_chapter_api_link: String,
    pub last_chapter_number: u32,
    pub last_chapter_api_link: String,
    pub total_number_of_verses: u32,
    #[serde(default)]
    pub is_apocryphal: Option<bool>,
}
impl Book {
    /// Inclusive chapter number range for this book.
    /// Honors `first_chapter_number..=last_chapter_number` when populated
    /// (for example Additions to Esther chapters `10..=16`), falling back to
    /// `1..=number_of_chapters`.
    pub fn chapter_range(&self) -> std::ops::RangeInclusive<u32> {
        if self.first_chapter_number > 0 && self.last_chapter_number >= self.first_chapter_number {
            self.first_chapter_number..=self.last_chapter_number
        } else if self.number_of_chapters > 0 {
            1..=self.number_of_chapters
        } else {
            std::ops::RangeInclusive::new(1, 0)
        }
    }
}
/// Response wrapper for books in a translation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationBooksResponse {
    pub translation: Translation,
    pub books: Vec<Book>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationComplete {
    pub translation: Translation,
    pub books: Vec<CompleteBook>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CompleteBook {
    pub id: String,
    pub name: String,
    pub common_name: String,
    #[serde(default)]
    pub title: Option<String>,
    pub order: u32,
    pub number_of_chapters: u32,
    pub total_number_of_verses: u32,
    #[serde(default)]
    pub is_apocryphal: Option<bool>,
    pub chapters: Vec<CompleteChapterData>,
}
/// Per-reader audio timings payload from Free Use Bible API:
/// - Single-chapter endpoint (`chapter.json`) returns a relative API link (`String`).
/// - Complete-translation bundle (`complete.json`) inlines verse start seconds (`Vec<f64>`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum AudioTimingsSource {
    Link(String),
    Inline(Vec<f64>),
}

impl AudioTimingsSource {
    pub fn as_link(&self) -> Option<&str> {
        match self {
            Self::Link(url) => Some(url.as_str()),
            Self::Inline(_) => None,
        }
    }

    #[cfg(test)]
    pub fn as_inline(&self) -> Option<&[f64]> {
        match self {
            Self::Inline(verses) => Some(verses.as_slice()),
            Self::Link(_) => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CompleteChapterData {
    pub number_of_verses: u32,
    #[serde(default)]
    pub this_chapter_audio_links: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub this_chapter_audio_timings: Option<std::collections::HashMap<String, AudioTimingsSource>>,
    pub chapter: ChapterData,
}

/// Simplified chapter content item returned by Free Use Bible API `*.simple.json`
/// endpoints (single plain `text` string per verse/heading/subtitle for lean
/// parsing in search, AI, and low-RAM contexts).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SimpleChapterContent {
    Heading {
        #[serde(default)]
        text: String,
    },
    LineBreak {
        #[serde(default)]
        paragraph: Option<String>,
    },
    Verse {
        number: u32,
        #[serde(default)]
        text: String,
    },
    HebrewSubtitle {
        #[serde(default)]
        text: String,
    },
}

impl From<SimpleChapterContent> for ChapterContent {
    fn from(item: SimpleChapterContent) -> Self {
        match item {
            SimpleChapterContent::Heading { text } => Self::Heading {
                content: if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text]
                },
            },
            SimpleChapterContent::LineBreak { paragraph } => Self::LineBreak { paragraph },
            SimpleChapterContent::Verse { number, text } => Self::Verse {
                number,
                content: vec![VerseContent::Plain(text)],
            },
            SimpleChapterContent::HebrewSubtitle { text } => Self::HebrewSubtitle {
                content: vec![VerseContent::Plain(text)],
            },
        }
    }
}

/// Simplified chapter data from `{chapter}.simple.json` or `complete.simple.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SimpleChapterData {
    pub number: u32,
    #[serde(default)]
    pub content: Vec<SimpleChapterContent>,
    #[serde(default)]
    pub footnotes: Vec<ChapterFootnote>,
}

impl SimpleChapterData {
    pub fn into_chapter_data(self) -> ChapterData {
        ChapterData {
            number: self.number,
            content: self.content.into_iter().map(ChapterContent::from).collect(),
            footnotes: self.footnotes,
        }
    }
}

/// Simplified single-chapter response (`/{translation}/{book}/{chapter}.simple.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimpleChapterResponse {
    pub translation: Translation,
    pub book: Book,
    #[serde(default)]
    pub this_chapter_link: String,
    #[serde(default)]
    pub this_chapter_audio_links: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub this_chapter_audio_timings: Option<std::collections::HashMap<String, AudioTimingsSource>>,
    #[serde(default)]
    pub this_chapter_words_link: Option<String>,
    #[serde(default)]
    pub next_chapter_api_link: Option<String>,
    #[serde(default)]
    pub next_chapter_audio_links: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub next_chapter_audio_timings: Option<std::collections::HashMap<String, AudioTimingsSource>>,
    #[serde(default)]
    pub previous_chapter_api_link: Option<String>,
    #[serde(default)]
    pub number_of_verses: u32,
    pub chapter: SimpleChapterData,
}

impl SimpleChapterResponse {
    pub fn into_chapter_response(self) -> ChapterResponse {
        ChapterResponse {
            translation: self.translation,
            book: self.book,
            this_chapter_link: self.this_chapter_link,
            this_chapter_audio_links: self.this_chapter_audio_links,
            this_chapter_audio_timings: self.this_chapter_audio_timings,
            this_chapter_words_link: self.this_chapter_words_link,
            next_chapter_api_link: self.next_chapter_api_link,
            next_chapter_audio_links: self.next_chapter_audio_links,
            next_chapter_audio_timings: self.next_chapter_audio_timings,
            previous_chapter_api_link: self.previous_chapter_api_link,
            number_of_verses: self.number_of_verses,
            chapter: self.chapter.into_chapter_data(),
        }
    }
}

/// Simplified chapter entry inside `/{translation}/complete.simple.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SimpleCompleteChapterData {
    #[serde(default)]
    pub number_of_verses: u32,
    #[serde(default)]
    pub this_chapter_audio_links: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub this_chapter_audio_timings: Option<std::collections::HashMap<String, AudioTimingsSource>>,
    pub chapter: SimpleChapterData,
}

/// Simplified book entry inside `/{translation}/complete.simple.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SimpleCompleteBook {
    pub id: String,
    pub name: String,
    pub common_name: String,
    #[serde(default)]
    pub title: Option<String>,
    pub order: u32,
    pub number_of_chapters: u32,
    pub total_number_of_verses: u32,
    #[serde(default)]
    pub is_apocryphal: Option<bool>,
    pub chapters: Vec<SimpleCompleteChapterData>,
}

/// Complete translation bundle using simplified plain-text chapter payloads
/// (`/{translation}/complete.simple.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimpleTranslationComplete {
    pub translation: Translation,
    pub books: Vec<SimpleCompleteBook>,
}

impl SimpleTranslationComplete {
    pub fn into_translation_complete(self) -> TranslationComplete {
        TranslationComplete {
            translation: self.translation,
            books: self
                .books
                .into_iter()
                .map(|book| CompleteBook {
                    id: book.id,
                    name: book.name,
                    common_name: book.common_name,
                    title: book.title,
                    order: book.order,
                    number_of_chapters: book.number_of_chapters,
                    total_number_of_verses: book.total_number_of_verses,
                    is_apocryphal: book.is_apocryphal,
                    chapters: book
                        .chapters
                        .into_iter()
                        .map(|ch| CompleteChapterData {
                            number_of_verses: ch.number_of_verses,
                            this_chapter_audio_links: ch.this_chapter_audio_links,
                            this_chapter_audio_timings: ch.this_chapter_audio_timings,
                            chapter: ch.chapter.into_chapter_data(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}
/// Full chapter response from the API
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterResponse {
    pub translation: Translation,
    pub book: Book,
    pub this_chapter_link: String,
    #[serde(default)]
    pub this_chapter_audio_links: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub this_chapter_audio_timings: Option<std::collections::HashMap<String, AudioTimingsSource>>,
    #[serde(default)]
    pub this_chapter_words_link: Option<String>,
    #[serde(default)]
    pub next_chapter_api_link: Option<String>,
    #[serde(default)]
    pub next_chapter_audio_links: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub next_chapter_audio_timings: Option<std::collections::HashMap<String, AudioTimingsSource>>,
    #[serde(default)]
    pub previous_chapter_api_link: Option<String>,
    pub number_of_verses: u32,
    pub chapter: ChapterData,
}
/// Chapter data containing verses and footnotes
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChapterData {
    pub number: u32,
    pub content: Vec<ChapterContent>,
    #[serde(default)]
    pub footnotes: Vec<ChapterFootnote>,
}
/// Union type for chapter content items
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChapterContent {
    Heading {
        content: Vec<String>,
    },
    LineBreak {
        #[serde(default)]
        paragraph: Option<String>,
    },
    Verse {
        number: u32,
        content: Vec<VerseContent>,
    },
    HebrewSubtitle {
        content: Vec<VerseContent>,
    },
}
/// Verse content can be plain text, formatted text, or special elements.
///
/// # Variant Order (Important for `#[serde(untagged)]`)
///
/// This enum uses `#[serde(untagged)]` deserialization, which means variant order matters!
/// Serde will try each variant in declaration order until one successfully deserializes.
///
/// The variants are ordered to ensure correct matching:
/// 1. `Plain(String)` - Only matches JSON strings, never objects
/// 2. `Formatted` - Matches objects with required `text` field (+ optional `poem`, `words_of_jesus`)
/// 3. `FootnoteRef` - Matches objects with required `note_id` field (u32)
/// 4. `InlineHeading` - Matches objects with required `heading` field (String)
/// 5. `InlineLineBreak` - Matches objects with required `line_break` field (bool)
/// 6. `Unknown` - Fallback for any unrecognized JSON value (prevents deserialization failures)
///
/// Each struct variant has distinct required fields with different types, so matching
/// should be unambiguous. The HelloAO Bible API sends objects with distinct shapes.
/// The Unknown variant ensures forward compatibility with new API response shapes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum VerseContent {
    /// Plain text - only matches JSON strings
    Plain(String),
    /// Formatted text with optional styling - matches objects with `text` field
    Formatted(FormattedText),
    /// Footnote reference - matches objects with `note_id` field
    FootnoteRef(FootnoteReference),
    /// Inline heading - matches objects with `heading` field
    InlineHeading(InlineHeadingContent),
    /// Inline line break - matches objects with `line_break` field
    InlineLineBreak(InlineLineBreakContent),
    /// Unknown/unrecognized content - fallback to prevent deserialization failures
    Unknown(serde_json::Value),
}
/// Formatted text with optional poem indentation or Words of Jesus marking
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FormattedText {
    pub text: String,
    #[serde(default)]
    pub poem: Option<u8>,
    #[serde(default)]
    pub words_of_jesus: Option<bool>,
}
/// Reference to a footnote
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteReference {
    pub note_id: u32,
}
/// Inline heading within a verse
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InlineHeadingContent {
    pub heading: String,
}
/// Inline line break within a verse
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InlineLineBreakContent {
    pub line_break: bool,
    #[serde(default)]
    pub paragraph: Option<String>,
}
/// Footnote information
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterFootnote {
    pub note_id: u32,
    pub text: String,
    #[serde(default)]
    pub reference: Option<FootnoteVerseReference>,
    #[serde(default)]
    pub caller: Option<String>,
}
/// Verse reference for a footnote
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FootnoteVerseReference {
    pub chapter: u32,
    pub verse: u32,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Commentary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub license_url: Option<String>,
    #[serde(default)]
    pub license_notes: Option<String>,
    pub english_name: String,
    pub language: String,
    pub text_direction: String,
    #[serde(default)]
    pub number_of_books: u32,
    #[serde(default)]
    pub total_number_of_chapters: u32,
    #[serde(default)]
    pub total_number_of_verses: u32,
    #[serde(default)]
    pub total_number_of_profiles: Option<u32>,
    #[serde(default)]
    pub list_of_profiles_api_link: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableCommentariesResponse {
    pub commentaries: Vec<Commentary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentaryBook {
    pub id: String,
    #[serde(default)]
    pub commentary_id: Option<String>,
    pub name: String,
    pub common_name: String,
    #[serde(default)]
    pub introduction: Option<String>,
    pub order: u32,
    #[serde(default)]
    pub number_of_chapters: u32,
    #[serde(default)]
    pub total_number_of_verses: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentaryChapterResponse {
    #[serde(default)]
    pub commentary: Commentary,
    pub book: CommentaryBook,
    #[serde(default)]
    pub next_chapter_api_link: Option<String>,
    #[serde(default)]
    pub previous_chapter_api_link: Option<String>,
    #[serde(default)]
    pub number_of_verses: u32,
    pub chapter: CommentaryChapterData,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentaryChapterData {
    pub number: u32,
    #[serde(default)]
    pub introduction: Option<String>,
    #[serde(default, deserialize_with = "deserialize_commentary_chapter_content")]
    pub content: Vec<CommentaryVerse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentaryVerse {
    pub number: u32,
    #[serde(default, deserialize_with = "deserialize_commentary_verse_content")]
    pub content: Vec<String>,
}

fn push_extracted_commentary_item(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        serde_json::Value::Object(_) => {
            if let Ok(chapter_item) = serde_json::from_value::<ChapterContent>(value.clone()) {
                match chapter_item {
                    ChapterContent::Heading { content } => {
                        let joined = content
                            .into_iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !joined.is_empty() {
                            out.push(joined);
                        }
                    }
                    ChapterContent::Verse { content, .. }
                    | ChapterContent::HebrewSubtitle { content } => {
                        let text = verse_to_plain_text(&content);
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            out.push(trimmed.to_string());
                        }
                    }
                    ChapterContent::LineBreak { .. } => {}
                }
                return;
            }
            if let Ok(verse_item) = serde_json::from_value::<VerseContent>(value.clone()) {
                match verse_item {
                    VerseContent::Plain(s) => {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            out.push(trimmed.to_string());
                        }
                    }
                    VerseContent::Formatted(f) => {
                        let trimmed = f.text.trim();
                        if !trimmed.is_empty() {
                            out.push(trimmed.to_string());
                        }
                    }
                    VerseContent::InlineHeading(h) => {
                        let trimmed = h.heading.trim();
                        if !trimmed.is_empty() {
                            out.push(trimmed.to_string());
                        }
                    }
                    VerseContent::FootnoteRef(_) | VerseContent::InlineLineBreak(_) => {}
                    VerseContent::Unknown(v) => {
                        if let Some(arr) = v.get("content").and_then(|c| c.as_array()) {
                            for nested in arr {
                                push_extracted_commentary_item(nested, out);
                            }
                        } else if let Some(s) = v.get("text").and_then(|t| t.as_str()) {
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                out.push(trimmed.to_string());
                            }
                        }
                    }
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for nested in arr {
                push_extracted_commentary_item(nested, out);
            }
        }
        _ => {}
    }
}

fn deserialize_commentary_verse_content<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    let mut out = Vec::new();
    if let Some(val) = raw {
        push_extracted_commentary_item(&val, &mut out);
    }
    Ok(out)
}

fn deserialize_commentary_chapter_content<'de, D>(
    deserializer: D,
) -> Result<Vec<CommentaryVerse>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let items = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let mut verses = Vec::new();
    for item in items {
        if let Ok(v) = serde_json::from_value::<CommentaryVerse>(item) {
            verses.push(v);
        }
    }
    Ok(verses)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossRefChapterResponse {
    #[serde(default)]
    pub number_of_references: Option<u32>,
    pub chapter: CrossRefChapterData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossRefChapterData {
    pub number: u32,
    pub content: Vec<CrossRefVerse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossRefVerse {
    pub verse: u32,
    pub references: Vec<CrossRefReference>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossRefReference {
    pub book: String,
    pub chapter: u32,
    pub verse: u32,
    #[serde(default)]
    pub end_verse: Option<u32>,
    #[serde(default)]
    pub score: Option<i32>,
}

pub async fn fetch_translations() -> Result<Vec<Translation>, String> {
    let url = format!("{}/available_translations.json", BIBLE_API_BASE);
    let data: AvailableTranslationsResponse =
        fetch_bible_json(&url, "fetch translations", MAX_CATALOG_BYTES).await?;
    Ok(data.translations)
}
/// Fetch books for a specific translation
pub async fn fetch_books(translation: &str) -> Result<Vec<Book>, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let url = format!(
        "{}/{}/books.json",
        BIBLE_API_BASE,
        urlencoding::encode(translation),
    );
    let data: TranslationBooksResponse =
        fetch_bible_json(&url, "fetch books", MAX_CHAPTER_OR_DATASET_BYTES).await?;
    Ok(data.books)
}
/// Fetch a specific chapter
pub async fn fetch_chapter(
    translation: &str,
    book: &str,
    chapter: u32,
) -> Result<ChapterResponse, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let book = validate_path_segment(book, "book")?;
    let url = format!(
        "{}/{}/{}/{}.json",
        BIBLE_API_BASE,
        urlencoding::encode(translation),
        urlencoding::encode(book),
        chapter,
    );
    fetch_bible_json(&url, "fetch chapter", MAX_CHAPTER_OR_DATASET_BYTES).await
}

/// Validate and resolve a relative or absolute Bible API link strictly to
/// `https://bible.helloao.org/api/...`, rejecting protocol-relative URLs,
/// embedded credentials, explicit ports, path traversal, and foreign hosts.
pub fn validate_bible_api_url(api_link: &str) -> Option<String> {
    if api_link.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let trimmed = api_link.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.contains('\\') {
        return None;
    }
    if trimmed.split(['/', '?', '#']).any(|seg| {
        seg == "."
            || seg == ".."
            || seg.eq_ignore_ascii_case("%2e")
            || seg.eq_ignore_ascii_case("%2e%2e")
            || seg.eq_ignore_ascii_case(".%2e")
            || seg.eq_ignore_ascii_case("%2e.")
    }) {
        return None;
    }
    let resolved = if trimmed.starts_with('/') {
        format!("https://bible.helloao.org{trimmed}")
    } else if trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        return None;
    };
    let parsed = url::Url::parse(&resolved).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("bible.helloao.org")
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !parsed.path().starts_with("/api/")
    {
        return None;
    }
    Some(parsed.to_string())
}

/// Fetch a chapter by an API-supplied link (e.g. `next_chapter_api_link`) after
/// validating strict origin pinning, HTTP status, timeout, and a 4 MiB body cap.
pub async fn fetch_chapter_by_api_link(api_link: &str) -> Result<ChapterResponse, String> {
    let url = validate_bible_api_url(api_link)
        .ok_or_else(|| format!("Refusing untrusted Bible API link: {api_link}"))?;
    fetch_bible_json(&url, "prefetch chapter", MAX_CHAPTER_OR_DATASET_BYTES).await
}

/// Fetch the simplified plain-text chapter endpoint (`{chapter}.simple.json`).
pub async fn fetch_chapter_simple(
    translation: &str,
    book: &str,
    chapter: u32,
) -> Result<SimpleChapterResponse, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let book = validate_path_segment(book, "book")?;
    let url = format!(
        "{}/{}/{}/{}.simple.json",
        BIBLE_API_BASE,
        urlencoding::encode(translation),
        urlencoding::encode(book),
        chapter,
    );
    fetch_bible_json(&url, "fetch simple chapter", MAX_CHAPTER_OR_DATASET_BYTES).await
}

/// Prefer `{chapter}.simple.json` for plain-text / search / AI / low-RAM paths,
/// gracefully falling back to `{chapter}.json` if the simplified endpoint is unavailable.
pub async fn fetch_chapter_plain_text_preferred(
    translation: &str,
    book: &str,
    chapter: u32,
) -> Result<ChapterResponse, String> {
    match fetch_chapter_simple(translation, book, chapter).await {
        Ok(simple) => Ok(simple.into_chapter_response()),
        Err(simple_err) => {
            log::debug!(
                "Simple chapter endpoint unavailable for {translation}/{book}/{chapter} ({simple_err}); falling back to full chapter JSON"
            );
            fetch_chapter(translation, book, chapter).await
        }
    }
}

pub async fn fetch_complete_translation(
    translation: &str,
) -> Result<TranslationComplete, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let raw_url = format!(
        "{}/{}/complete.json",
        BIBLE_API_BASE,
        urlencoding::encode(translation),
    );
    let url = validate_bible_api_url(&raw_url)
        .ok_or_else(|| "Refusing untrusted Bible API URL while fetch complete translation".to_string())?;
    let client = redirect_following_http_client()?;
    let response = send_with_custom_timeout(
        client.get(&url),
        COMPLETE_TRANSLATION_TIMEOUT,
        "fetch complete translation",
    )
    .await?;
    check_bible_http_status(response.status(), "fetch complete translation")?;
    read_response_json_bounded(response, MAX_COMPLETE_TRANSLATION_BYTES)
        .await
        .map_err(|e| format!("Failed to parse complete translation: {}", e))
}

/// Fetch the simplified complete translation bundle (`complete.simple.json`)
/// for lower memory overhead during offline indexing/search on web & mobile.
pub async fn fetch_complete_translation_simple(
    translation: &str,
) -> Result<SimpleTranslationComplete, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let raw_url = format!(
        "{}/{}/complete.simple.json",
        BIBLE_API_BASE,
        urlencoding::encode(translation),
    );
    let url = validate_bible_api_url(&raw_url)
        .ok_or_else(|| "Refusing untrusted Bible API URL while fetch simple complete translation".to_string())?;
    let client = redirect_following_http_client()?;
    let response = send_with_custom_timeout(
        client.get(&url),
        COMPLETE_TRANSLATION_TIMEOUT,
        "fetch simple complete translation",
    )
    .await?;
    check_bible_http_status(response.status(), "fetch simple complete translation")?;
    read_response_json_bounded(response, MAX_COMPLETE_TRANSLATION_BYTES)
        .await
        .map_err(|e| format!("Failed to parse simple complete translation: {}", e))
}

/// Prefer `complete.simple.json` for search/low-RAM offline downloads, falling
/// back gracefully to `complete.json` if unavailable for the requested translation.
pub async fn fetch_complete_translation_for_search_or_low_ram(
    translation: &str,
) -> Result<TranslationComplete, String> {
    match fetch_complete_translation_simple(translation).await {
        Ok(simple) => Ok(simple.into_translation_complete()),
        Err(simple_err) => {
            log::debug!(
                "complete.simple.json unavailable for {translation} ({simple_err}); falling back to complete.json"
            );
            fetch_complete_translation(translation).await
        }
    }
}
pub async fn fetch_commentaries() -> Result<Vec<Commentary>, String> {
    let url = format!("{}/available_commentaries.json", BIBLE_API_BASE);
    let data: AvailableCommentariesResponse =
        fetch_bible_json(&url, "fetch commentaries", MAX_CATALOG_BYTES).await?;
    Ok(data.commentaries)
}
pub async fn fetch_commentary_chapter(
    commentary: &str,
    book: &str,
    chapter: u32,
) -> Result<CommentaryChapterResponse, String> {
    let commentary = validate_path_segment(commentary, "commentary")?;
    let book = validate_path_segment(book, "book")?;
    let url = format!(
        "{}/c/{}/{}/{}.json",
        BIBLE_API_BASE,
        urlencoding::encode(commentary),
        urlencoding::encode(book),
        chapter,
    );
    fetch_bible_json(
        &url,
        "fetch commentary chapter",
        MAX_CHAPTER_OR_DATASET_BYTES,
    )
    .await
}
pub async fn fetch_cross_references(
    book: &str,
    chapter: u32,
) -> Result<CrossRefChapterResponse, String> {
    let book = validate_path_segment(book, "book")?;
    let url = format!(
        "{}/d/open-cross-ref/{}/{}.json",
        BIBLE_API_BASE,
        urlencoding::encode(book),
        chapter,
    );
    fetch_bible_json(
        &url,
        "fetch cross references",
        MAX_CHAPTER_OR_DATASET_BYTES,
    )
    .await
}
/// Build and validate the API URL for a specific chapter (useful for NIP-84 r tag).
pub fn try_get_chapter_api_url(
    translation: &str,
    book: &str,
    chapter: u32,
) -> Result<String, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let book = validate_path_segment(book, "book")?;
    Ok(format!(
        "{}/{}/{}/{}.json",
        BIBLE_API_BASE,
        urlencoding::encode(translation),
        urlencoding::encode(book),
        chapter,
    ))
}

/// Get the API URL for a specific chapter (useful for NIP-84 r tag).
/// Returns an empty string if `translation` or `book` fails path-segment validation.
pub fn get_chapter_api_url(translation: &str, book: &str, chapter: u32) -> String {
    try_get_chapter_api_url(translation, book, chapter).unwrap_or_default()
}
/// Get the display reference for a verse (e.g., "John 3:16 (BSB)")
pub fn format_verse_reference(
    book_name: &str,
    chapter: u32,
    verse: u32,
    translation: &str,
) -> String {
    format!("{} {}:{} ({})", book_name, chapter, verse, translation)
}

/// Get the display reference for an arbitrary verse selection.
pub fn format_selected_verses_reference(
    book_name: &str,
    chapter: u32,
    verses: &[u32],
    translation: &str,
) -> String {
    let mut verses = verses.to_vec();
    verses.sort_unstable();
    verses.dedup();
    match verses.as_slice() {
        [] => format!("{} {} ({})", book_name, chapter, translation),
        [verse] => format_verse_reference(book_name, chapter, *verse, translation),
        _ => {
            let mut segments = Vec::new();
            let mut start = verses[0];
            let mut end = verses[0];
            for verse in verses.iter().copied().skip(1) {
                if verse == end + 1 {
                    end = verse;
                    continue;
                }
                if start == end {
                    segments.push(start.to_string());
                } else {
                    segments.push(format!("{}-{}", start, end));
                }
                start = verse;
                end = verse;
            }
            if start == end {
                segments.push(start.to_string());
            } else {
                segments.push(format!("{}-{}", start, end));
            }
            format!(
                "{} {}:{} ({})",
                book_name,
                chapter,
                segments.join(","),
                translation
            )
        }
    }
}
impl VerseContent {
    /// Extract plain text from verse content
    pub fn as_text(&self) -> Option<&str> {
        match self {
            VerseContent::Plain(s) => Some(s),
            VerseContent::Formatted(f) => Some(&f.text),
            _ => None,
        }
    }
}
impl ChapterContent {
    /// Get verse number if this is a verse
    pub fn verse_number(&self) -> Option<u32> {
        match self {
            ChapterContent::Verse { number, .. } => Some(*number),
            _ => None,
        }
    }
    /// Get verse content if this is a verse
    pub fn verse_content(&self) -> Option<&Vec<VerseContent>> {
        match self {
            ChapterContent::Verse { content, .. } => Some(content),
            _ => None,
        }
    }
    /// Check if this is a verse
    pub fn is_verse(&self) -> bool {
        matches!(self, ChapterContent::Verse { .. })
    }
    /// Get heading text if this is a heading
    pub fn heading_text(&self) -> Option<String> {
        match self {
            ChapterContent::Heading { content } => Some(content.join(" ")),
            _ => None,
        }
    }
}
/// Extract plain text from a verse's content
/// Uses fold to avoid intermediate Vec allocation and adds spaces between pieces
pub fn verse_to_plain_text(content: &[VerseContent]) -> String {
    content
        .iter()
        .filter_map(|c| c.as_text())
        .fold(String::new(), |mut acc, t| {
            if !acc.is_empty() {
                acc.push(' ');
            }
            acc.push_str(t);
            acc
        })
}
/// Common English translations to prioritize
pub const RECOMMENDED_TRANSLATIONS: &[&str] = &["BSB", "eng_kjv", "eng_asv", "ENGWEBP"];
/// Filter and sort translations, prioritizing recommended ones
pub fn sort_translations_by_priority(
    translations: Vec<Translation>,
    favorites: &[String],
) -> Vec<Translation> {
    let mut result = translations;
    result.sort_by(|a, b| {
        let a_fav = favorites.iter().position(|f| f == &a.id);
        let b_fav = favorites.iter().position(|f| f == &b.id);
        let a_rec = RECOMMENDED_TRANSLATIONS.iter().position(|&x| x == a.id);
        let b_rec = RECOMMENDED_TRANSLATIONS.iter().position(|&x| x == b.id);
        let a_rank = a_fav
            .map(|p| (0, p))
            .or_else(|| a_rec.map(|p| (1, p)));
        let b_rank = b_fav
            .map(|p| (0, p))
            .or_else(|| b_rec.map(|p| (1, p)));
        match (a_rank, b_rank) {
            (Some(ar), Some(br)) => ar.cmp(&br),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => {
                let a_lang = a.language_english_name.as_deref().unwrap_or("");
                let b_lang = b.language_english_name.as_deref().unwrap_or("");
                a_lang.cmp(b_lang).then_with(|| a.english_name.cmp(&b.english_name))
            }
        }
    });
    result
}
pub fn group_by_language(
    translations: &[Translation],
) -> BTreeMap<String, Vec<Translation>> {
    let mut groups: BTreeMap<String, Vec<Translation>> = BTreeMap::new();
    for t in translations {
        let lang = t
            .language_english_name
            .as_deref()
            .unwrap_or("Unknown")
            .to_string();
        groups.entry(lang).or_default().push(t.clone());
    }
    groups
}

fn sorted_chapter_numbers(book: &CompleteBook) -> Vec<u32> {
    let mut nums: Vec<u32> = book.chapters.iter().map(|c| c.chapter.number).collect();
    if nums.is_empty() && book.number_of_chapters > 0 {
        return (1..=book.number_of_chapters).collect();
    }
    nums.sort_unstable();
    nums.dedup();
    nums
}

pub fn build_chapter_response_from_offline(
    complete: &TranslationComplete,
    book_id: &str,
    chapter_num: u32,
) -> Option<ChapterResponse> {
    let translation_id = validate_path_segment(&complete.translation.id, "translation").ok()?;
    let book_id = validate_path_segment(book_id, "book").ok()?;
    let book = complete.books.iter().find(|b| b.id == book_id)?;
    let chapter_data = book
        .chapters
        .iter()
        .find(|c| c.chapter.number == chapter_num)?;

    let chapters = sorted_chapter_numbers(book);
    let first_chapter = chapters.first().copied().unwrap_or(1);
    let last_chapter = chapters
        .last()
        .copied()
        .unwrap_or_else(|| book.number_of_chapters.max(first_chapter));

    let enc_translation = urlencoding::encode(translation_id);
    let enc_book = urlencoding::encode(&book.id);
    let (prev_link, next_link) = compute_adjacent_chapter_links(
        &complete.books,
        translation_id,
        book_id,
        chapter_num,
    );

    Some(ChapterResponse {
        translation: complete.translation.clone(),
        book: Book {
            id: book.id.clone(),
            name: book.name.clone(),
            common_name: book.common_name.clone(),
            title: book.title.clone(),
            order: book.order,
            number_of_chapters: book.number_of_chapters,
            first_chapter_number: first_chapter,
            first_chapter_api_link: format!(
                "/api/{}/{}/{}.json",
                enc_translation, enc_book, first_chapter
            ),
            last_chapter_number: last_chapter,
            last_chapter_api_link: format!(
                "/api/{}/{}/{}.json",
                enc_translation, enc_book, last_chapter
            ),
            total_number_of_verses: book.total_number_of_verses,
            is_apocryphal: book.is_apocryphal,
        },
        this_chapter_link: format!(
            "/api/{}/{}/{}.json",
            enc_translation, enc_book, chapter_num
        ),
        this_chapter_audio_links: chapter_data.this_chapter_audio_links.clone(),
        this_chapter_audio_timings: chapter_data.this_chapter_audio_timings.clone(),
        this_chapter_words_link: None,
        next_chapter_api_link: next_link,
        next_chapter_audio_links: None,
        next_chapter_audio_timings: None,
        previous_chapter_api_link: prev_link,
        number_of_verses: chapter_data.number_of_verses,
        chapter: chapter_data.chapter.clone(),
    })
}

fn compute_adjacent_chapter_links(
    books: &[CompleteBook],
    translation_id: &str,
    book_id: &str,
    chapter_num: u32,
) -> (Option<String>, Option<String>) {
    let Ok(translation_id) = validate_path_segment(translation_id, "translation") else {
        return (None, None);
    };
    let Ok(book_id) = validate_path_segment(book_id, "book") else {
        return (None, None);
    };
    let Some(idx) = books.iter().position(|b| b.id == book_id) else {
        return (None, None);
    };
    let enc_translation = urlencoding::encode(translation_id);
    let enc_book = urlencoding::encode(book_id);
    let chapters = sorted_chapter_numbers(&books[idx]);
    let pos = chapters.iter().position(|&n| n == chapter_num);

    let prev_link = match pos {
        Some(p) if p > 0 => Some(format!(
            "/api/{}/{}/{}.json",
            enc_translation,
            enc_book,
            chapters[p - 1]
        )),
        _ => books[..idx].iter().rev().find_map(|prev_book| {
            let valid_prev_id = validate_path_segment(&prev_book.id, "book").ok()?;
            let prev_last = sorted_chapter_numbers(prev_book).last().copied()?;
            Some(format!(
                "/api/{}/{}/{}.json",
                enc_translation,
                urlencoding::encode(valid_prev_id),
                prev_last
            ))
        }),
    };

    let next_link = match pos {
        Some(p) if p + 1 < chapters.len() => Some(format!(
            "/api/{}/{}/{}.json",
            enc_translation,
            enc_book,
            chapters[p + 1]
        )),
        _ => books[idx + 1..].iter().find_map(|next_book| {
            let valid_next_id = validate_path_segment(&next_book.id, "book").ok()?;
            let next_first = sorted_chapter_numbers(next_book).first().copied()?;
            Some(format!(
                "/api/{}/{}/{}.json",
                enc_translation,
                urlencoding::encode(valid_next_id),
                next_first
            ))
        }),
    };

    (prev_link, next_link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_single_selected_verse() {
        assert_eq!(
            format_selected_verses_reference("John", 3, &[16], "BSB"),
            "John 3:16 (BSB)"
        );
    }

    #[test]
    fn formats_contiguous_selected_verses() {
        assert_eq!(
            format_selected_verses_reference("John", 3, &[16, 17, 18], "BSB"),
            "John 3:16-18 (BSB)"
        );
    }

    #[test]
    fn formats_non_contiguous_selected_verses() {
        assert_eq!(
            format_selected_verses_reference("John", 3, &[16, 18, 19, 21], "BSB"),
            "John 3:16,18-19,21 (BSB)"
        );
    }

    #[test]
    fn normalizes_unsorted_duplicate_selected_verses() {
        assert_eq!(
            format_selected_verses_reference("John", 3, &[19, 16, 18, 18, 17], "BSB"),
            "John 3:16-19 (BSB)"
        );
    }

    fn make_chapter_data(number: u32) -> CompleteChapterData {
        CompleteChapterData {
            number_of_verses: 25,
            this_chapter_audio_links: None,
            this_chapter_audio_timings: None,
            chapter: ChapterData {
                number,
                content: vec![],
                footnotes: vec![],
            },
        }
    }

    fn make_test_translation() -> TranslationComplete {
        TranslationComplete {
            translation: Translation {
                id: "BSB".to_string(),
                name: "Berean Standard Bible".to_string(),
                english_name: "Berean Standard Bible".to_string(),
                website: None,
                license_url: None,
                short_name: "BSB".to_string(),
                language: "en".to_string(),
                language_name: None,
                language_english_name: None,
                text_direction: "LTR".to_string(),
                available_formats: vec![],
                list_of_books_api_link: String::new(),
                number_of_books: 3,
                total_number_of_chapters: 153,
                total_number_of_verses: 4000,
                number_of_apocryphal_books: None,
                complete_translation_api_link: None,
                sha256: None,
                license: None,
            },
            books: vec![
                CompleteBook {
                    id: "GEN".to_string(),
                    name: "Genesis".to_string(),
                    common_name: "Genesis".to_string(),
                    title: None,
                    order: 1,
                    number_of_chapters: 50,
                    total_number_of_verses: 1533,
                    is_apocryphal: None,
                    chapters: (1..=50).map(make_chapter_data).collect(),
                },
                CompleteBook {
                    id: "EXO".to_string(),
                    name: "Exodus".to_string(),
                    common_name: "Exodus".to_string(),
                    title: None,
                    order: 2,
                    number_of_chapters: 40,
                    total_number_of_verses: 1213,
                    is_apocryphal: None,
                    chapters: (1..=40).map(make_chapter_data).collect(),
                },
                CompleteBook {
                    id: "LEV".to_string(),
                    name: "Leviticus".to_string(),
                    common_name: "Leviticus".to_string(),
                    title: None,
                    order: 3,
                    number_of_chapters: 27,
                    total_number_of_verses: 859,
                    is_apocryphal: None,
                    chapters: (1..=27).map(make_chapter_data).collect(),
                },
            ],
        }
    }

    #[test]
    fn adjacent_links_within_same_book() {
        let complete = make_test_translation();
        let resp = build_chapter_response_from_offline(&complete, "EXO", 5).unwrap();
        assert_eq!(
            resp.previous_chapter_api_link,
            Some("/api/BSB/EXO/4.json".to_string())
        );
        assert_eq!(
            resp.next_chapter_api_link,
            Some("/api/BSB/EXO/6.json".to_string())
        );
    }

    #[test]
    fn next_link_crosses_to_next_book() {
        let complete = make_test_translation();
        let resp = build_chapter_response_from_offline(&complete, "GEN", 50).unwrap();
        assert_eq!(
            resp.previous_chapter_api_link,
            Some("/api/BSB/GEN/49.json".to_string())
        );
        assert_eq!(
            resp.next_chapter_api_link,
            Some("/api/BSB/EXO/1.json".to_string())
        );
    }

    #[test]
    fn prev_link_crosses_to_previous_book() {
        let complete = make_test_translation();
        let resp = build_chapter_response_from_offline(&complete, "LEV", 1).unwrap();
        assert_eq!(
            resp.previous_chapter_api_link,
            Some("/api/BSB/EXO/40.json".to_string())
        );
        assert_eq!(
            resp.next_chapter_api_link,
            Some("/api/BSB/LEV/2.json".to_string())
        );
    }

    #[test]
    fn first_chapter_of_first_book_has_no_prev() {
        let complete = make_test_translation();
        let resp = build_chapter_response_from_offline(&complete, "GEN", 1).unwrap();
        assert_eq!(resp.previous_chapter_api_link, None);
        assert_eq!(
            resp.next_chapter_api_link,
            Some("/api/BSB/GEN/2.json".to_string())
        );
    }

    #[test]
    fn last_chapter_of_last_book_has_no_next() {
        let complete = make_test_translation();
        let resp = build_chapter_response_from_offline(&complete, "LEV", 27).unwrap();
        assert_eq!(
            resp.previous_chapter_api_link,
            Some("/api/BSB/LEV/26.json".to_string())
        );
        assert_eq!(resp.next_chapter_api_link, None);
    }

    #[test]
    fn returns_none_for_unknown_book() {
        let complete = make_test_translation();
        assert!(build_chapter_response_from_offline(&complete, "REV", 1).is_none());
    }

    #[test]
    fn returns_none_for_invalid_chapter() {
        let complete = make_test_translation();
        assert!(build_chapter_response_from_offline(&complete, "GEN", 51).is_none());
    }

    #[test]
    fn audio_timings_source_deserializes_link_and_inline_arrays() {
        let link_json = r#"{"gilbert": "/api/BSB/GEN/1.gilbert.audioTimings.json"}"#;
        let link_map: std::collections::HashMap<String, AudioTimingsSource> =
            serde_json::from_str(link_json).unwrap();
        assert_eq!(
            link_map.get("gilbert").and_then(|s| s.as_link()),
            Some("/api/BSB/GEN/1.gilbert.audioTimings.json")
        );

        let inline_json = r#"{"gilbert": [0.0, 4.2, 9.8]}"#;
        let inline_map: std::collections::HashMap<String, AudioTimingsSource> =
            serde_json::from_str(inline_json).unwrap();
        assert_eq!(
            inline_map.get("gilbert").and_then(|s| s.as_inline()),
            Some(&[0.0, 4.2, 9.8][..])
        );
    }

    #[test]
    fn offline_response_includes_this_chapter_link() {
        let complete = make_test_translation();
        let resp = build_chapter_response_from_offline(&complete, "EXO", 3).unwrap();
        assert_eq!(resp.this_chapter_link, "/api/BSB/EXO/3.json");
        assert_eq!(
            resp.book.first_chapter_api_link,
            "/api/BSB/EXO/1.json"
        );
        assert_eq!(
            resp.book.last_chapter_api_link,
            "/api/BSB/EXO/40.json"
        );
    }

    #[test]
    fn deserializes_plain_and_paragraph_line_breaks() {
        let plain: ChapterContent =
            serde_json::from_str(r#"{"type":"line_break"}"#).expect("plain line_break");
        assert_eq!(plain, ChapterContent::LineBreak { paragraph: None });
        let para: ChapterContent = serde_json::from_str(
            r#"{"type":"line_break","paragraph":"p"}"#,
        )
        .expect("paragraph line_break");
        assert_eq!(
            para,
            ChapterContent::LineBreak {
                paragraph: Some("p".to_string())
            }
        );
    }

    #[test]
    fn translation_short_name_defaults_safely_when_missing_or_null() {
        let missing_json = r#"{
            "id": "eng_webp",
            "name": "World English Bible",
            "englishName": "World English Bible",
            "language": "eng",
            "textDirection": "ltr",
            "availableFormats": ["json"],
            "listOfBooksApiLink": "/api/eng_webp/books.json",
            "numberOfBooks": 66,
            "totalNumberOfChapters": 1189,
            "totalNumberOfVerses": 31102
        }"#;
        let t_missing: Translation = serde_json::from_str(missing_json).expect("missing shortName");
        assert_eq!(t_missing.short_name, "eng_webp");
        assert_eq!(t_missing.display_short_name(), "eng_webp");

        let null_json = r#"{
            "id": "deu_lut",
            "name": "Lutherbibel",
            "englishName": "Luther Bible",
            "shortName": null,
            "language": "deu",
            "textDirection": "ltr"
        }"#;
        let t_null: Translation = serde_json::from_str(null_json).expect("null shortName");
        assert_eq!(t_null.short_name, "deu_lut");
        assert_eq!(t_null.display_short_name(), "deu_lut");
    }

    #[test]
    fn commentary_content_deserializes_plain_strings_and_structured_items() {
        let json = r#"{
            "number": 1,
            "introduction": "Chapter intro",
            "content": [
                { "type": "heading", "content": ["Section Header"] },
                { "type": "line_break" },
                {
                    "type": "verse",
                    "number": 1,
                    "content": [
                        "Plain paragraph.",
                        { "text": "Formatted paragraph.", "poem": 1 },
                        { "heading": "Inline note" },
                        { "noteId": 3 },
                        { "type": "verse", "number": 1, "content": ["Nested ", { "text": "verse text." }] }
                    ]
                }
            ]
        }"#;
        let parsed: CommentaryChapterData =
            serde_json::from_str(json).expect("mixed commentary chapter");
        assert_eq!(parsed.content.len(), 1);
        assert_eq!(parsed.content[0].number, 1);
        assert_eq!(
            parsed.content[0].content,
            vec![
                "Plain paragraph.".to_string(),
                "Formatted paragraph.".to_string(),
                "Inline note".to_string(),
                "Nested  verse text.".to_string(),
            ]
        );
    }

    #[test]
    fn book_chapter_range_and_offline_nav_handle_non_one_based_chapters() {
        let mut complete = make_test_translation();
        complete.books = vec![
            CompleteBook {
                id: "EST".to_string(),
                name: "Esther".to_string(),
                common_name: "Esther".to_string(),
                title: None,
                order: 17,
                number_of_chapters: 10,
                total_number_of_verses: 167,
                is_apocryphal: Some(false),
                chapters: (1..=10).map(make_chapter_data).collect(),
            },
            CompleteBook {
                id: "ADE".to_string(),
                name: "Additions to Esther".to_string(),
                common_name: "Additions to Esther".to_string(),
                title: None,
                order: 18,
                number_of_chapters: 7,
                total_number_of_verses: 107,
                is_apocryphal: Some(true),
                chapters: (10..=16).map(make_chapter_data).collect(),
            },
            CompleteBook {
                id: "JOB".to_string(),
                name: "Job".to_string(),
                common_name: "Job".to_string(),
                title: None,
                order: 19,
                number_of_chapters: 42,
                total_number_of_verses: 1070,
                is_apocryphal: Some(false),
                chapters: (1..=42).map(make_chapter_data).collect(),
            },
        ];

        // Additions to Esther starts at chapter 10 and ends at chapter 16.
        let ade_10 = build_chapter_response_from_offline(&complete, "ADE", 10).unwrap();
        assert_eq!(ade_10.book.first_chapter_number, 10);
        assert_eq!(ade_10.book.last_chapter_number, 16);
        assert_eq!(ade_10.book.chapter_range(), 10..=16);
        assert_eq!(
            ade_10.previous_chapter_api_link.as_deref(),
            Some("/api/BSB/EST/10.json")
        );
        assert_eq!(
            ade_10.next_chapter_api_link.as_deref(),
            Some("/api/BSB/ADE/11.json")
        );

        let ade_16 = build_chapter_response_from_offline(&complete, "ADE", 16).unwrap();
        assert_eq!(
            ade_16.previous_chapter_api_link.as_deref(),
            Some("/api/BSB/ADE/15.json")
        );
        assert_eq!(
            ade_16.next_chapter_api_link.as_deref(),
            Some("/api/BSB/JOB/1.json")
        );

        // Next link from EST 10 crosses into ADE 10 (not hardcoded ADE 1).
        let est_10 = build_chapter_response_from_offline(&complete, "EST", 10).unwrap();
        assert_eq!(
            est_10.next_chapter_api_link.as_deref(),
            Some("/api/BSB/ADE/10.json")
        );

        // Prev link from JOB 1 crosses into ADE 16 (not hardcoded ADE 7).
        let job_1 = build_chapter_response_from_offline(&complete, "JOB", 1).unwrap();
        assert_eq!(
            job_1.previous_chapter_api_link.as_deref(),
            Some("/api/BSB/ADE/16.json")
        );
    }

    #[test]
    fn bible_http_status_and_complete_timeout_bounds() {
        assert!(check_bible_http_status(reqwest::StatusCode::OK, "test").is_ok());
        let err = check_bible_http_status(reqwest::StatusCode::NOT_FOUND, "fetch chapter")
            .unwrap_err();
        assert!(err.contains("404"));
        assert!(COMPLETE_TRANSLATION_TIMEOUT >= Duration::from_secs(60));
        assert!(MAX_COMPLETE_TRANSLATION_BYTES >= 16 * 1024 * 1024);
    }

    #[test]
    fn validate_bible_api_url_pins_origin_and_rejects_traversal_and_tricks() {
        assert_eq!(
            validate_bible_api_url("/api/BSB/JHN/4.json").as_deref(),
            Some("https://bible.helloao.org/api/BSB/JHN/4.json")
        );
        assert_eq!(
            validate_bible_api_url("https://bible.helloao.org/api/BSB/JHN/4.simple.json")
                .as_deref(),
            Some("https://bible.helloao.org/api/BSB/JHN/4.simple.json")
        );
        for bad in [
            "",
            "//evil.example/api/BSB/JHN/4.json",
            "@evil.example/api/BSB/JHN/4.json",
            "https://bible.helloao.org@evil.example/api/BSB/JHN/4.json",
            "http://bible.helloao.org/api/BSB/JHN/4.json",
            "https://bible.helloao.org:8443/api/BSB/JHN/4.json",
            "https://127.0.0.1/api/BSB/JHN/4.json",
            "/api/../../etc/passwd",
            "/api/BSB/../JHN/4.json",
            "/api/BSB/%2e%2e/JHN/4.json",
            "\\evil.example/api/BSB/JHN/4.json",
            "https://bible.helloao.org/api/BSB/JHN/4.json\r\n",
            "https://bible.helloao.org/not-api/file.json",
        ] {
            assert_eq!(
                validate_bible_api_url(bad),
                None,
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn simple_chapter_and_complete_json_convert_to_standard_structures() {
        let simple_chapter_json = r#"{
            "translation": {
                "id": "BSB",
                "name": "Berean Standard Bible",
                "englishName": "Berean Standard Bible",
                "language": "eng",
                "textDirection": "ltr"
            },
            "book": {
                "id": "JHN",
                "name": "John",
                "commonName": "John",
                "order": 43,
                "numberOfChapters": 21,
                "firstChapterNumber": 1,
                "firstChapterApiLink": "/api/BSB/JHN/1.json",
                "lastChapterNumber": 21,
                "lastChapterApiLink": "/api/BSB/JHN/21.json",
                "totalNumberOfVerses": 879
            },
            "thisChapterLink": "/api/BSB/JHN/3.simple.json",
            "numberOfVerses": 36,
            "chapter": {
                "number": 3,
                "content": [
                    { "type": "heading", "text": "Jesus and Nicodemus" },
                    { "type": "verse", "number": 16, "text": "For God so loved the world", "footnotes": [], "paragraphs": [] },
                    { "type": "line_break", "paragraph": "p" },
                    { "type": "hebrew_subtitle", "text": "A Psalm", "footnotes": [] }
                ],
                "footnotes": []
            }
        }"#;
        let parsed: SimpleChapterResponse =
            serde_json::from_str(simple_chapter_json).expect("parses simple chapter");
        let standard = parsed.into_chapter_response();
        assert_eq!(standard.chapter.number, 3);
        assert_eq!(
            standard.chapter.content[0].heading_text().as_deref(),
            Some("Jesus and Nicodemus")
        );
        assert_eq!(standard.chapter.content[1].verse_number(), Some(16));
        assert_eq!(
            verse_to_plain_text(standard.chapter.content[1].verse_content().unwrap()),
            "For God so loved the world"
        );

        let simple_complete_json = r#"{
            "translation": {
                "id": "BSB",
                "name": "Berean Standard Bible",
                "englishName": "Berean Standard Bible",
                "language": "eng",
                "textDirection": "ltr"
            },
            "books": [
                {
                    "id": "JHN",
                    "name": "John",
                    "commonName": "John",
                    "title": null,
                    "order": 43,
                    "numberOfChapters": 1,
                    "totalNumberOfVerses": 1,
                    "chapters": [
                        {
                            "numberOfVerses": 1,
                            "chapter": {
                                "number": 3,
                                "content": [
                                    { "type": "verse", "number": 16, "text": "For God so loved the world", "footnotes": [] }
                                ],
                                "footnotes": []
                            }
                        }
                    ]
                }
            ]
        }"#;
        let complete: SimpleTranslationComplete =
            serde_json::from_str(simple_complete_json).expect("parses complete.simple.json");
        let converted = complete.into_translation_complete();
        let built = build_chapter_response_from_offline(&converted, "JHN", 3).unwrap();
        assert_eq!(
            verse_to_plain_text(built.chapter.content[0].verse_content().unwrap()),
            "For God so loved the world"
        );
    }

    #[test]
    fn translation_license_gates_ai_derivatives_and_attribution() {
        let mut t = make_test_translation().translation;

        // Public domain (CC0): AI & derivatives allowed, no attribution required.
        t.license = Some(TranslationLicense {
            attribution: "not-required".to_string(),
            commercial_use: "allowed".to_string(),
            derivatives: "allowed".to_string(),
            copyleft: false,
            public_domain: true,
        });
        assert!(t.allows_ai_processing());
        assert!(t.allows_derivatives());
        assert!(!t.requires_attribution());
        assert!(t.attribution_notice().is_none());

        // CC-BY-ND: derivatives = "not-allowed", attribution = "required".
        t.license_url = Some("https://creativecommons.org/licenses/by-nd/4.0/".to_string());
        t.license = Some(TranslationLicense {
            attribution: "required".to_string(),
            commercial_use: "allowed".to_string(),
            derivatives: "not-allowed".to_string(),
            copyleft: false,
            public_domain: false,
        });
        assert!(!t.allows_ai_processing());
        assert!(!t.allows_derivatives());
        assert!(t.requires_attribution());
        assert!(t
            .attribution_notice()
            .unwrap()
            .contains("Berean Standard Bible"));
        assert!(t
            .license_restriction_summary()
            .unwrap()
            .contains("does not permit derivative works"));

        // CC-BY-SA: derivatives allowed, copyleft + attribution notice included.
        t.license = Some(TranslationLicense {
            attribution: "required".to_string(),
            commercial_use: "allowed".to_string(),
            derivatives: "allowed".to_string(),
            copyleft: true,
            public_domain: false,
        });
        assert!(t.allows_ai_processing());
        assert!(t.allows_derivatives());
        assert!(t.attribution_notice().unwrap().contains("Share-Alike"));
    }

    #[test]
    fn path_segment_validator_blocks_traversal_and_special_chars() {
        for ok in ["BSB", "eng_kjv", "1SA", "matthew-henry", "en.asad"] {
            assert_eq!(validate_path_segment(ok, "seg").unwrap(), ok);
        }
        for bad in [
            "",
            ".",
            "..",
            "a..b",
            "../books",
            "a/b",
            "a\\b",
            "a?foo=1",
            "a#frag",
            "a%2e%2e",
            "BSB\n",
            "BSB\x00",
            "BSB 1",
        ] {
            assert!(
                validate_path_segment(bad, "seg").is_err(),
                "path segment must be rejected: {bad:?}"
            );
        }
        assert!(try_get_chapter_api_url("..", "GEN", 1).is_err());
        assert_eq!(get_chapter_api_url("..", "GEN", 1), "");
        assert!(validate_bible_api_url("/api/./BSB/GEN/1.json").is_none());
        assert!(validate_bible_api_url("/api/%2e./BSB/GEN/1.json").is_none());

        let mut poisoned = make_test_translation();
        poisoned.translation.id = "..".to_string();
        assert!(build_chapter_response_from_offline(&poisoned, "GEN", 1).is_none());
    }
}
