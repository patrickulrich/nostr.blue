//! Extended Free Use Bible API datasets & V1.14–V1.16 endpoints:
//! - Verse of the Day & 750+ categorized topical passages (`verse-of-the-day`)
//! - Verse-level audio timings (`.audioTimings.json`)
//! - Berean Interlinear Hebrew/Aramaic/Greek word study (`bsb-interlinear`)
//! - STEPBible Strong's Lexicon (`stepbible-lexicon`)
//! - Theographic biblical people, places & events (`theographic`)
//! - History Globe geocoded biblical places (`history-globe`)
use crate::bible_api::{
    fetch_bible_json, validate_path_segment, MAX_CATALOG_BYTES, MAX_CHAPTER_OR_DATASET_BYTES,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const BIBLE_API_BASE: &str = "https://bible.helloao.org/api";

/// Resolve and strictly validate a relative API link (`/api/...` or bare
/// `d/...`) or full `https://bible.helloao.org/api/...` URL against the pinned
/// Free Use Bible API origin. Rejects protocol-relative URLs (`//`), path
/// traversal (`..`), backslashes, non-`https` schemes, foreign hosts, explicit
/// ports, and embedded credentials.
pub fn resolve_api_url(api_link: &str) -> Result<String, String> {
    let trimmed = api_link.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b.is_ascii_control())
        || (trimmed.contains("://") && !trimmed.starts_with("https://"))
    {
        return Err(format!("Refusing untrusted Bible API link: {api_link}"));
    }
    let candidate = if trimmed.starts_with("https://") || trimmed.starts_with('/') {
        trimmed.to_string()
    } else if trimmed.contains(':') || trimmed.starts_with('@') {
        return Err(format!("Refusing untrusted Bible API link: {api_link}"));
    } else {
        format!("/api/{trimmed}")
    };
    crate::bible_api::validate_bible_api_url(&candidate)
        .ok_or_else(|| format!("Refusing untrusted Bible API link: {api_link}"))
}

// ── Verse of the Day & Topical Categories (`verse-of-the-day`) ─────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatasetSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub english_name: String,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub license_url: Option<String>,
    #[serde(default)]
    pub license_notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CategorizedVerse {
    pub book: String,
    pub chapter: u32,
    pub verse: u32,
    #[serde(default)]
    pub end_verse: Option<u32>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub added_in: Option<i32>,
    #[serde(default)]
    pub removed_in: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseOfTheDayHoliday {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub month: Option<u32>,
    #[serde(default)]
    pub day: Option<u32>,
    #[serde(default)]
    pub dates: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseOfTheDayDataset {
    #[serde(default)]
    pub dataset: DatasetSummary,
    #[serde(default)]
    pub verses: Vec<CategorizedVerse>,
    #[serde(default)]
    pub holidays: Vec<VerseOfTheDayHoliday>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseCategoryHoliday {
    #[serde(default)]
    pub month: Option<u32>,
    #[serde(default)]
    pub day: Option<u32>,
    #[serde(default)]
    pub dates: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseCategorySummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub number_of_verses: u32,
    #[serde(default)]
    pub holiday: Option<VerseCategoryHoliday>,
    #[serde(default)]
    pub api_link: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseCategoriesResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    #[serde(default)]
    pub categories: Vec<VerseCategorySummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseCategoryVerse {
    pub book: String,
    pub chapter: u32,
    pub verse: u32,
    #[serde(default)]
    pub end_verse: Option<u32>,
    #[serde(default)]
    pub added_in: Option<i32>,
    #[serde(default)]
    pub removed_in: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseCategoryDetail {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub holiday: Option<VerseCategoryHoliday>,
    #[serde(default)]
    pub verses: Vec<VerseCategoryVerse>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VerseCategoryDetailResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    pub category: VerseCategoryDetail,
}

/// Deterministic result of picking the Verse of the Day for a calendar date.
#[derive(Debug, Clone, PartialEq)]
pub struct VerseOfTheDayPick {
    pub verse: CategorizedVerse,
    pub holiday: Option<VerseOfTheDayHoliday>,
}

pub async fn fetch_verse_of_the_day_dataset() -> Result<VerseOfTheDayDataset, String> {
    let url = format!("{BIBLE_API_BASE}/d/verse-of-the-day/verses.json");
    fetch_bible_json(&url, "fetch verse of the day dataset", MAX_CATALOG_BYTES).await
}

pub async fn fetch_verse_categories() -> Result<Vec<VerseCategorySummary>, String> {
    let url = format!("{BIBLE_API_BASE}/d/verse-of-the-day/categories.json");
    let data: VerseCategoriesResponse =
        fetch_bible_json(&url, "fetch verse categories", MAX_CATALOG_BYTES).await?;
    Ok(data.categories)
}

pub async fn fetch_verse_category(category_id: &str) -> Result<VerseCategoryDetail, String> {
    let category_id = validate_path_segment(category_id, "category_id")?;
    let url = format!(
        "{BIBLE_API_BASE}/d/verse-of-the-day/categories/{}.json",
        urlencoding::encode(category_id)
    );
    let data: VerseCategoryDetailResponse =
        fetch_bible_json(&url, "fetch verse category", MAX_CHAPTER_OR_DATASET_BYTES).await?;
    Ok(data.category)
}

/// 32-bit FNV-1a hash of UTF-8 bytes passed through MurmurHash3 `fmix32`.
/// Matches the Free Use Bible API Verse of the Day Convention byte-for-byte.
pub fn hash_verse_of_the_day_key(key: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in key.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85eb_ca6b);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0xc2b2_ae35);
    hash ^= hash >> 16;
    hash
}

/// Days since 1970-01-01 for a Gregorian calendar date (Howard Hinnant algorithm).
/// Returns `None` if `(year, month, day)` is not a valid calendar date.
pub fn days_since_epoch(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Convert Unix seconds to UTC Gregorian `(year, month, day)`.
pub fn date_parts_from_unix_secs(unix_secs: u64) -> (i32, u32, u32) {
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

fn format_iso_date(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

fn is_verse_in_use(verse: &CategorizedVerse, year: i32) -> bool {
    verse.added_in.is_none_or(|a| a <= year) && verse.removed_in.is_none_or(|r| year < r)
}

fn sort_candidates_by_key<'a>(
    candidates: &[&'a CategorizedVerse],
    prefix: &str,
) -> Vec<&'a CategorizedVerse> {
    let mut keyed: Vec<(&'a CategorizedVerse, String, u32)> = candidates
        .iter()
        .map(|&v| {
            let key = format!("{prefix}|{} {}:{}", v.book, v.chapter, v.verse);
            let hash = hash_verse_of_the_day_key(&key);
            (v, key, hash)
        })
        .collect();
    keyed.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.1.cmp(&b.1)));
    keyed.into_iter().map(|(v, _, _)| v).collect()
}

/// Pick the deterministic Verse of the Day for `(year, month, day)`.
/// Follows the Free Use Bible API Verse of the Day Convention:
/// holiday overrides on observed dates, non-repeating yearly shuffle otherwise.
pub fn pick_verse_of_the_day(
    verses: &[CategorizedVerse],
    holidays: &[VerseOfTheDayHoliday],
    year: i32,
    month: u32,
    day: u32,
    seed: &str,
    category: Option<&str>,
) -> Option<VerseOfTheDayPick> {
    let day_num = days_since_epoch(year, month, day)?;
    let jan1 = days_since_epoch(year, 1, 1)?;
    let day_of_year = (day_num - jan1) as usize;

    let in_use: Vec<&CategorizedVerse> = verses
        .iter()
        .filter(|v| is_verse_in_use(v, year))
        .collect();

    if let Some(cat) = category {
        let filtered: Vec<&CategorizedVerse> = in_use
            .into_iter()
            .filter(|v| v.categories.iter().any(|c| c == cat))
            .collect();
        if filtered.is_empty() {
            return None;
        }
        let sorted = sort_candidates_by_key(&filtered, &format!("{seed}|{year}"));
        return Some(VerseOfTheDayPick {
            verse: sorted[day_of_year % sorted.len()].clone(),
            holiday: None,
        });
    }

    let iso = format_iso_date(year, month, day);
    if let Some(holiday) = holidays.iter().find(|h| {
        (h.month == Some(month) && h.day == Some(day))
            || h.dates.as_ref().is_some_and(|ds| ds.iter().any(|d| d == &iso))
    }) {
        let holiday_verses: Vec<&CategorizedVerse> = in_use
            .iter()
            .copied()
            .filter(|v| v.categories.iter().any(|c| c == &holiday.id))
            .collect();
        if !holiday_verses.is_empty() {
            let sorted = sort_candidates_by_key(&holiday_verses, &format!("{seed}|{}", holiday.id));
            let pos = if let Some(ref dates) = holiday.dates {
                let year_prefix = format!("{year:04}-");
                let dates_in_year: Vec<&String> = dates
                    .iter()
                    .filter(|d| d.starts_with(&year_prefix))
                    .collect();
                let before = dates_in_year.iter().filter(|d| d.as_str() < iso.as_str()).count();
                i64::from(year) * (dates_in_year.len() as i64) + (before as i64)
            } else {
                i64::from(year)
            };
            let idx = pos.rem_euclid(sorted.len() as i64) as usize;
            return Some(VerseOfTheDayPick {
                verse: sorted[idx].clone(),
                holiday: Some(holiday.clone()),
            });
        }
    }

    let holiday_ids: HashSet<&str> = holidays.iter().map(|h| h.id.as_str()).collect();
    let regular: Vec<&CategorizedVerse> = in_use
        .into_iter()
        .filter(|v| !v.categories.iter().any(|c| holiday_ids.contains(c.as_str())))
        .collect();
    if regular.is_empty() {
        return None;
    }
    let sorted = sort_candidates_by_key(&regular, &format!("{seed}|{year}"));
    Some(VerseOfTheDayPick {
        verse: sorted[day_of_year % sorted.len()].clone(),
        holiday: None,
    })
}

// ── Audio Verse Timings (`.audioTimings.json`) ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioTimingsResponse {
    pub translation_id: String,
    pub book_id: String,
    pub chapter_number: u32,
    pub reader: String,
    #[serde(default)]
    pub audio_link: String,
    /// Start times in seconds for each verse (index 0 = verse 1).
    #[serde(default)]
    pub verses: Vec<f64>,
}

pub async fn fetch_audio_timings_by_link(api_link: &str) -> Result<AudioTimingsResponse, String> {
    let url = resolve_api_url(api_link)?;
    fetch_bible_json(&url, "fetch audio timings", MAX_CHAPTER_OR_DATASET_BYTES).await
}

pub async fn fetch_chapter_audio_timings(
    translation: &str,
    book: &str,
    chapter: u32,
    reader: &str,
) -> Result<AudioTimingsResponse, String> {
    let translation = validate_path_segment(translation, "translation")?;
    let book = validate_path_segment(book, "book")?;
    let reader = validate_path_segment(reader, "reader")?;
    let url = format!(
        "{BIBLE_API_BASE}/{}/{}/{chapter}.{}.audioTimings.json",
        urlencoding::encode(translation),
        urlencoding::encode(book),
        urlencoding::encode(reader),
    );
    fetch_bible_json(
        &url,
        "fetch chapter audio timings",
        MAX_CHAPTER_OR_DATASET_BYTES,
    )
    .await
}

/// Given chapter verse start times (index `i` = verse `i + 1`) and the audio
/// player's current playback position in seconds, return the active 1-based verse.
#[cfg(test)]
pub fn active_verse_for_time(timings: &[f64], current_time_secs: f64) -> Option<u32> {
    if timings.is_empty() || current_time_secs < 0.0 {
        return None;
    }
    // Count how many verses have started at or before `current_time_secs`.
    let started = timings.partition_point(|&start| start <= current_time_secs + 0.05);
    if started == 0 {
        None
    } else {
        Some(started as u32)
    }
}

/// Given chapter verse start times in chapter verse order (`timings[i]` matches
/// `verse_numbers[i]`) and the audio player's current playback position in seconds,
/// return the active verse number. Falls back to 1-based indexing if `verse_numbers`
/// is empty or shorter than `timings`.
pub fn active_verse_for_time_with_numbers(
    timings: &[f64],
    verse_numbers: &[u32],
    current_time_secs: f64,
) -> Option<u32> {
    if timings.is_empty() || current_time_secs < 0.0 {
        return None;
    }
    let started = timings.partition_point(|&start| start <= current_time_secs + 0.05);
    if started == 0 {
        return None;
    }
    let idx = started - 1;
    verse_numbers.get(idx).copied().or(Some(started as u32))
}

/// Resolve the audio start timestamp (seconds) for a specific verse number using
/// the chapter's actual ordered verse numbers (handling chapters with omitted verses).
pub fn start_time_for_verse(
    timings: &[f64],
    verse_numbers: &[u32],
    verse_num: u32,
) -> Option<f64> {
    if let Some(pos) = verse_numbers.iter().position(|&v| v == verse_num)
        && let Some(&start) = timings.get(pos)
    {
        return Some(start);
    }
    verse_num
        .checked_sub(1)
        .and_then(|idx| timings.get(idx as usize).copied())
}

// ── Berean Interlinear (`bsb-interlinear`) ─────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InterlinearWord {
    pub pos: u32,
    #[serde(default)]
    pub bsb_pos: u32,
    pub language: String,
    pub text: String,
    #[serde(default)]
    pub transliteration: Option<String>,
    #[serde(default)]
    pub parsing: Option<String>,
    #[serde(default)]
    pub parsing_full: Option<String>,
    #[serde(default)]
    pub strongs: Option<String>,
    #[serde(default)]
    pub gloss: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InterlinearVerse {
    pub verse: u32,
    #[serde(default)]
    pub words: Vec<InterlinearWord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InterlinearChapterData {
    pub number: u32,
    #[serde(default)]
    pub content: Vec<InterlinearVerse>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InterlinearChapterResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    pub chapter: InterlinearChapterData,
}

/// Normalize all Strong's numbers in a `bsb-interlinear` chapter response to
/// canonical 4-digit zero-padded suffix-stripped IDs (e.g. `H430` / `H0430G` -> `H0430`),
/// clearing invalid or malformed entries to `None`.
pub fn normalize_interlinear_strongs(resp: &mut InterlinearChapterResponse) {
    for verse in &mut resp.chapter.content {
        for word in &mut verse.words {
            word.strongs = word
                .strongs
                .as_deref()
                .and_then(normalize_strongs_id);
        }
    }
}

pub async fn fetch_interlinear_chapter(
    book: &str,
    chapter: u32,
) -> Result<InterlinearChapterResponse, String> {
    let book = validate_path_segment(book, "book")?;
    let url = format!(
        "{BIBLE_API_BASE}/d/bsb-interlinear/{}/{chapter}.json",
        urlencoding::encode(book),
    );
    let mut data: InterlinearChapterResponse = fetch_bible_json(
        &url,
        "fetch interlinear chapter",
        MAX_CHAPTER_OR_DATASET_BYTES,
    )
    .await?;
    normalize_interlinear_strongs(&mut data);
    Ok(data)
}

// ── STEPBible Lexicon (`stepbible-lexicon`) ────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LexiconSense {
    pub id: String,
    pub language: String,
    pub lemma: String,
    #[serde(default)]
    pub transliteration: Option<String>,
    #[serde(default)]
    pub part_of_speech: Option<String>,
    #[serde(default)]
    pub gloss: Option<String>,
    #[serde(default)]
    pub definition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LexiconEntry {
    pub id: String,
    pub language: String,
    #[serde(default)]
    pub senses: Vec<LexiconSense>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LexiconEntryResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    pub entry: LexiconEntry,
}

/// Normalize a Strong's ID like `"G3056"`, `"g3056"`, `"H430"`, or `"H0430G"`
/// into the 4-digit zero-padded, suffix-stripped base identifier (`"G3056"`, `"H0430"`)
/// expected by `stepbible-lexicon` and `bsb-interlinear`.
pub fn normalize_strongs_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let prefix = chars.next()?.to_ascii_uppercase();
    if prefix != 'H' && prefix != 'G' {
        return None;
    }
    let rest = chars.as_str();
    let digit_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let digits = &rest[..digit_end];
    let suffix = &rest[digit_end..];
    if digits.is_empty() || !suffix.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let num: u32 = digits.parse().ok()?;
    if num == 0 || num > 9999 {
        return None;
    }
    Some(format!("{prefix}{num:04}"))
}

pub async fn fetch_lexicon_entry(strongs: &str) -> Result<LexiconEntry, String> {
    let normalized = normalize_strongs_id(strongs)
        .ok_or_else(|| format!("Invalid Strong's identifier: {strongs}"))?;
    let url = format!(
        "{BIBLE_API_BASE}/d/stepbible-lexicon/lexicon/{}.json",
        urlencoding::encode(&normalized),
    );
    let data: LexiconEntryResponse =
        fetch_bible_json(&url, "fetch lexicon entry", MAX_CHAPTER_OR_DATASET_BYTES).await?;
    Ok(data.entry)
}

// ── Theographic & History Globe Entities (`theographic`, `history-globe`) ──

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterEntityPerson {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub is_proper_name: Option<bool>,
    #[serde(default)]
    pub gender: Option<String>,
    #[serde(default)]
    pub birth_year: Option<i32>,
    #[serde(default)]
    pub death_year: Option<i32>,
    #[serde(default)]
    pub api_link: String,
    #[serde(default)]
    pub verses: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterEntityPlace {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub feature_type: Option<String>,
    #[serde(default)]
    pub latitude: Option<f64>,
    #[serde(default)]
    pub longitude: Option<f64>,
    #[serde(default)]
    pub api_link: String,
    #[serde(default)]
    pub verses: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterEntityEvent {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub start_date: Option<String>,
    #[serde(default)]
    pub api_link: String,
    #[serde(default)]
    pub verses: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterEntitiesData {
    #[serde(default)]
    pub number: u32,
    #[serde(default)]
    pub people: Vec<ChapterEntityPerson>,
    #[serde(default)]
    pub places: Vec<ChapterEntityPlace>,
    #[serde(default)]
    pub events: Vec<ChapterEntityEvent>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterEntitiesResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    #[serde(default)]
    pub chapter: ChapterEntitiesData,
    #[serde(default)]
    pub number_of_people: u32,
    #[serde(default)]
    pub number_of_places: u32,
    #[serde(default)]
    pub number_of_events: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EntityRef {
    pub id: String,
    #[serde(rename = "type")]
    pub entity_type: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api_link: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EntityVerseRef {
    pub book: String,
    pub chapter: u32,
    pub verse: u32,
    #[serde(default)]
    pub end_chapter: Option<u32>,
    #[serde(default)]
    pub end_verse: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatasetPerson {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub also_called: Vec<String>,
    #[serde(default)]
    pub gender: Option<String>,
    #[serde(default)]
    pub description: Vec<String>,
    #[serde(default)]
    pub birth_year: Option<i32>,
    #[serde(default)]
    pub death_year: Option<i32>,
    #[serde(default)]
    pub birth_place: Option<EntityRef>,
    #[serde(default)]
    pub death_place: Option<EntityRef>,
    #[serde(default)]
    pub father: Vec<EntityRef>,
    #[serde(default)]
    pub mother: Vec<EntityRef>,
    #[serde(default)]
    pub partners: Vec<EntityRef>,
    #[serde(default)]
    pub children: Vec<EntityRef>,
    #[serde(default)]
    pub siblings: Vec<EntityRef>,
    #[serde(default)]
    pub member_of: Vec<EntityRef>,
    #[serde(default)]
    pub events: Vec<EntityRef>,
    #[serde(default)]
    pub references: Vec<EntityVerseRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonDetailResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    pub person: DatasetPerson,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatasetPlace {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub feature_type: Option<String>,
    #[serde(default)]
    pub latitude: Option<f64>,
    #[serde(default)]
    pub longitude: Option<f64>,
    #[serde(default)]
    pub precision: Option<String>,
    #[serde(default)]
    pub description: Vec<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub people: Vec<EntityRef>,
    #[serde(default)]
    pub events: Vec<EntityRef>,
    #[serde(default)]
    pub references: Vec<EntityVerseRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlaceDetailResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    pub place: DatasetPlace,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DatasetEvent {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub start_date: Option<String>,
    #[serde(default)]
    pub duration: Option<String>,
    #[serde(default)]
    pub participants: Vec<EntityRef>,
    #[serde(default)]
    pub locations: Vec<EntityRef>,
    #[serde(default)]
    pub groups: Vec<EntityRef>,
    #[serde(default)]
    pub references: Vec<EntityVerseRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventDetailResponse {
    #[serde(default)]
    pub dataset: DatasetSummary,
    pub event: DatasetEvent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntityDetail {
    Person(Box<DatasetPerson>),
    Place(DatasetPlace),
    Event(DatasetEvent),
}

pub async fn fetch_chapter_entities(
    dataset: &str,
    book: &str,
    chapter: u32,
) -> Result<ChapterEntitiesResponse, String> {
    let dataset = validate_path_segment(dataset, "dataset")?;
    let book = validate_path_segment(book, "book")?;
    let url = format!(
        "{BIBLE_API_BASE}/d/{}/{}/{chapter}.json",
        urlencoding::encode(dataset),
        urlencoding::encode(book),
    );
    fetch_bible_json(&url, "fetch chapter entities", MAX_CHAPTER_OR_DATASET_BYTES).await
}

pub async fn fetch_theographic_chapter(
    book: &str,
    chapter: u32,
) -> Result<ChapterEntitiesResponse, String> {
    fetch_chapter_entities("theographic", book, chapter).await
}

pub async fn fetch_history_globe_chapter(
    book: &str,
    chapter: u32,
) -> Result<ChapterEntitiesResponse, String> {
    fetch_chapter_entities("history-globe", book, chapter).await
}

pub async fn fetch_entity_detail(entity_type: &str, api_link: &str) -> Result<EntityDetail, String> {
    let url = resolve_api_url(api_link)?;
    match entity_type {
        "people" => {
            let data: PersonDetailResponse =
                fetch_bible_json(&url, "fetch person detail", MAX_CHAPTER_OR_DATASET_BYTES).await?;
            Ok(EntityDetail::Person(Box::new(data.person)))
        }
        "places" => {
            let data: PlaceDetailResponse =
                fetch_bible_json(&url, "fetch place detail", MAX_CHAPTER_OR_DATASET_BYTES).await?;
            Ok(EntityDetail::Place(data.place))
        }
        "events" => {
            let data: EventDetailResponse =
                fetch_bible_json(&url, "fetch event detail", MAX_CHAPTER_OR_DATASET_BYTES).await?;
            Ok(EntityDetail::Event(data.event))
        }
        other => Err(format!("Unsupported entity type: {other}")),
    }
}

/// Format a signed biblical year (negative = BC, positive = AD).
pub fn format_biblical_year(year: i32) -> String {
    if year < 0 {
        format!("{} BC", year.unsigned_abs())
    } else if year > 0 {
        format!("{year} AD")
    } else {
        "1 BC".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn votd_hash_matches_reference_spec_vectors() {
        // Exact test vectors from bible-api/packages/free-use-bible-api/verseOfTheDay.spec.ts
        assert_eq!(hash_verse_of_the_day_key(""), 2_872_998_923);
        assert_eq!(hash_verse_of_the_day_key("a"), 444_641_715);
        assert_eq!(hash_verse_of_the_day_key("|JHN 3:16"), 3_773_609_941);
        assert_eq!(hash_verse_of_the_day_key("my-app|PSA 23:1"), 3_194_902_081);
        assert_eq!(hash_verse_of_the_day_key("é|GEN 1:1"), 3_708_505_705);
    }

    #[test]
    fn days_since_epoch_matches_reference_spec_vectors() {
        assert_eq!(days_since_epoch(1970, 1, 1), Some(0));
        assert_eq!(days_since_epoch(1969, 12, 31), Some(-1));
        assert_eq!(days_since_epoch(2026, 10, 27), Some(20_753));
        assert_eq!(days_since_epoch(2926, 1, 1), Some(349_172));
        assert_eq!(days_since_epoch(1, 1, 1), Some(-719_162));
        assert_eq!(days_since_epoch(2926, 2, 29), None);
        assert_eq!(days_since_epoch(2024, 2, 29), Some(19_782));
    }

    #[test]
    fn date_parts_round_trip() {
        let secs = 20_753u64 * 86_400 + 43_200;
        assert_eq!(date_parts_from_unix_secs(secs), (2026, 10, 27));
    }

    #[test]
    fn votd_does_not_repeat_within_year_and_honors_holidays() {
        let mut verses: Vec<CategorizedVerse> = (0..400u32)
            .map(|i| CategorizedVerse {
                book: "PSA".to_string(),
                chapter: i / 10 + 1,
                verse: i % 10 + 1,
                end_verse: None,
                categories: vec![if i % 2 == 0 { "hope" } else { "peace" }.to_string()],
                added_in: None,
                removed_in: None,
            })
            .collect();
        verses.push(CategorizedVerse {
            book: "LUK".to_string(),
            chapter: 2,
            verse: 7,
            end_verse: None,
            categories: vec!["christmas".to_string()],
            added_in: None,
            removed_in: None,
        });
        let holidays = vec![VerseOfTheDayHoliday {
            id: "christmas".to_string(),
            name: "Christmas".to_string(),
            month: Some(12),
            day: Some(25),
            dates: None,
        }];

        // Christmas picks the holiday verse.
        let xmas = pick_verse_of_the_day(&verses, &holidays, 2026, 12, 25, "", None).unwrap();
        assert_eq!(xmas.verse.book, "LUK");
        assert_eq!(xmas.holiday.unwrap().id, "christmas");

        // Regular days never pick the holiday verse and never repeat in a year.
        let mut seen = HashSet::new();
        for day_offset in 0..365u64 {
            let (y, m, d) = date_parts_from_unix_secs(
                (days_since_epoch(2026, 1, 1).unwrap() as u64 + day_offset) * 86_400,
            );
            if m == 12 && d == 25 {
                continue;
            }
            let pick = pick_verse_of_the_day(&verses, &holidays, y, m, d, "", None).unwrap();
            assert_ne!(pick.verse.book, "LUK");
            let key = format!("{} {}:{}", pick.verse.book, pick.verse.chapter, pick.verse.verse);
            assert!(seen.insert(key), "duplicate verse on {y}-{m:02}-{d:02}");
        }
        assert_eq!(seen.len(), 364);
    }

    #[test]
    fn active_verse_binary_search_finds_spoken_verse() {
        let timings = vec![1.5, 5.2, 10.0, 14.8];
        assert_eq!(active_verse_for_time(&timings, 0.5), None);
        assert_eq!(active_verse_for_time(&timings, 1.5), Some(1));
        assert_eq!(active_verse_for_time(&timings, 5.19), Some(2));
        assert_eq!(active_verse_for_time(&timings, 9.0), Some(2));
        assert_eq!(active_verse_for_time(&timings, 20.0), Some(4));
    }

    #[test]
    fn chapter_verse_order_handles_omitted_verses() {
        // E.g. Acts 8 omits verse 37 in some critical-text translations: verses [36, 38, 39]
        let timings = vec![10.0, 20.0, 30.0];
        let verse_numbers = vec![36, 38, 39];
        assert_eq!(active_verse_for_time_with_numbers(&timings, &verse_numbers, 12.0), Some(36));
        assert_eq!(active_verse_for_time_with_numbers(&timings, &verse_numbers, 22.0), Some(38));
        assert_eq!(active_verse_for_time_with_numbers(&timings, &verse_numbers, 35.0), Some(39));
        assert_eq!(start_time_for_verse(&timings, &verse_numbers, 38), Some(20.0));
        assert_eq!(start_time_for_verse(&timings, &verse_numbers, 39), Some(30.0));
    }

    #[test]
    fn strongs_normalization_pads_and_strips_suffixes() {
        assert_eq!(normalize_strongs_id("g3056").as_deref(), Some("G3056"));
        assert_eq!(normalize_strongs_id("H430").as_deref(), Some("H0430"));
        assert_eq!(normalize_strongs_id("H0430G").as_deref(), Some("H0430"));
        assert_eq!(normalize_strongs_id("h00430a").as_deref(), Some("H0430"));
        assert_eq!(normalize_strongs_id("H0001G").as_deref(), Some("H0001"));
        assert_eq!(normalize_strongs_id("G0000"), None);
        assert_eq!(normalize_strongs_id("H10000"), None);
        assert_eq!(normalize_strongs_id("H0430/../etc"), None);
        assert_eq!(normalize_strongs_id("H0430 123"), None);
        assert_eq!(normalize_strongs_id("invalid"), None);

        let mut interlinear = InterlinearChapterResponse {
            dataset: DatasetSummary::default(),
            chapter: InterlinearChapterData {
                number: 1,
                content: vec![InterlinearVerse {
                    verse: 1,
                    words: vec![
                        InterlinearWord {
                            pos: 1,
                            bsb_pos: 1,
                            language: "hebrew".to_string(),
                            text: "אֱלֹהִים".to_string(),
                            transliteration: None,
                            parsing: None,
                            parsing_full: None,
                            strongs: Some("H430G".to_string()),
                            gloss: Some("God".to_string()),
                        },
                        InterlinearWord {
                            pos: 2,
                            bsb_pos: 2,
                            language: "hebrew".to_string(),
                            text: "x".to_string(),
                            transliteration: None,
                            parsing: None,
                            parsing_full: None,
                            strongs: Some("H430/../bad".to_string()),
                            gloss: None,
                        },
                    ],
                }],
            },
        };
        normalize_interlinear_strongs(&mut interlinear);
        assert_eq!(
            interlinear.chapter.content[0].words[0].strongs.as_deref(),
            Some("H0430")
        );
        assert_eq!(interlinear.chapter.content[0].words[1].strongs, None);
    }

    #[test]
    fn resolve_api_url_pins_origin_and_rejects_untrusted_links() {
        assert_eq!(
            resolve_api_url("/api/BSB/GEN/1.gilbert.audioTimings.json").unwrap(),
            "https://bible.helloao.org/api/BSB/GEN/1.gilbert.audioTimings.json"
        );
        assert_eq!(
            resolve_api_url("d/theographic/people/abraham.json").unwrap(),
            "https://bible.helloao.org/api/d/theographic/people/abraham.json"
        );
        assert_eq!(
            resolve_api_url("https://bible.helloao.org/api/d/theographic/places/jerusalem.json")
                .unwrap(),
            "https://bible.helloao.org/api/d/theographic/places/jerusalem.json"
        );

        for bad in [
            "",
            "   ",
            "http://bible.helloao.org/api/BSB/GEN/1.json",
            "https://evil.example/api/BSB/GEN/1.json",
            "http://169.254.169.254/latest/meta-data",
            "https://127.0.0.1/api/BSB/GEN/1.json",
            "https://bible.helloao.org:8443/api/BSB/GEN/1.json",
            "https://user:pass@bible.helloao.org/api/BSB/GEN/1.json",
            "//evil.example/api/BSB/GEN/1.json",
            "\\\\evil.example/api/BSB/GEN/1.json",
            "../etc/passwd",
            "/api/../../etc/passwd",
            "d/theographic/../secret.json",
            "d/theographic/%2e%2e/secret.json",
            "https://bible.helloao.org/not-api/file.json",
            "@evil.example/api/x.json",
            "javascript:alert(1)",
        ] {
            assert!(
                resolve_api_url(bad).is_err(),
                "untrusted Bible API link must be rejected: {bad}"
            );
        }
    }
}
