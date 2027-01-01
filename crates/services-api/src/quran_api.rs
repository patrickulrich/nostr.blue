//! Quran API client for fetching editions, surahs, and ayahs.
//!
//! Uses the Al Quran Cloud API (https://api.alquran.cloud/v1).
//! Free, no authentication required, MIT licensed.
pub use crate::scripture_ref::{
    parse_quran_reference, pick_daily_ayah, DailyAyahRef, ParsedQuranRef, CURATED_DAILY_AYAHS,
};
use crate::bible_api::validate_path_segment;
use nostrblue_platform::http::{get_with_timeout, read_response_json_bounded};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const QURAN_API_BASE: &str = "https://api.alquran.cloud/v1";
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const MAX_SURAH_BYTES: usize = 4 * 1024 * 1024;
const MAX_COMPLETE_QURAN_BYTES: usize = 16 * 1024 * 1024;

fn validate_quran_edition_segment<'a>(segment: &'a str, label: &str) -> Result<&'a str, String> {
    let valid = validate_path_segment(segment, label)?;
    if valid.contains(',') {
        return Err(format!("Invalid {label} path segment"));
    }
    Ok(valid)
}

fn validate_quran_surah_param(surah: &str) -> Result<&str, String> {
    if surah == "all" {
        return Ok(surah);
    }
    if surah.is_empty()
        || surah.starts_with('0')
        || !surah.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Invalid Quran surah parameter".to_string());
    }
    match surah.parse::<u32>() {
        Ok(1..=114) => Ok(surah),
        _ => Err("Invalid Quran surah parameter (expected 'all' or 1..=114)".to_string()),
    }
}

fn validate_quran_search_query(query: &str) -> Result<&str, String> {
    let trimmed = query.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || query.bytes().any(|b| b.is_ascii_control())
    {
        return Err("Invalid Quran search query".to_string());
    }
    Ok(trimmed)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Edition {
    pub identifier: String,
    pub language: String,
    pub name: String,
    #[serde(rename = "englishName")]
    pub english_name: String,
    pub format: String,
    #[serde(rename = "type")]
    pub edition_type: String,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SurahRef {
    pub number: u32,
    pub name: String,
    #[serde(rename = "englishName")]
    pub english_name: String,
    #[serde(rename = "englishNameTranslation")]
    pub english_name_translation: String,
    #[serde(rename = "numberOfAyahs")]
    pub number_of_ayahs: u32,
    #[serde(rename = "revelationType")]
    pub revelation_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ayah {
    pub number: u32,
    pub text: String,
    #[serde(rename = "numberInSurah")]
    pub number_in_surah: u32,
    #[serde(default)]
    pub juz: u32,
    #[serde(default)]
    pub manzil: u32,
    #[serde(default)]
    pub page: u32,
    #[serde(default)]
    pub ruku: u32,
    #[serde(rename = "hizbQuarter", default)]
    pub hizb_quarter: u32,
    #[serde(rename = "sajda")]
    pub sajda: SajdaInfo,
    #[serde(default)]
    pub audio: Option<String>,
    #[serde(rename = "audioSecondary", default)]
    pub audio_secondary: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    #[serde(untagged)]
pub enum SajdaInfo {
    Bool(bool),
    Object { id: u32, recommended: bool, obligatory: bool },
}

impl SajdaInfo {
    pub fn is_sajda(&self) -> bool {
        match self {
            SajdaInfo::Bool(b) => *b,
            SajdaInfo::Object { .. } => true,
        }
    }

    #[cfg(test)]
    pub fn is_obligatory(&self) -> bool {
        match self {
            SajdaInfo::Bool(_) => false,
            SajdaInfo::Object { obligatory, .. } => *obligatory,
        }
    }
}

impl Default for SajdaInfo {
    fn default() -> Self {
        SajdaInfo::Bool(false)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SurahData {
    pub number: u32,
    pub name: String,
    #[serde(rename = "englishName")]
    pub english_name: String,
    #[serde(rename = "englishNameTranslation")]
    pub english_name_translation: String,
    #[serde(rename = "revelationType")]
    pub revelation_type: String,
    #[serde(rename = "numberOfAyahs")]
    pub number_of_ayahs: u32,
    pub ayahs: Vec<Ayah>,
    pub edition: Edition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchData {
    pub count: u32,
    pub matches: Vec<SearchMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchMatch {
    pub number: u32,
    pub text: String,
    #[serde(rename = "numberInSurah")]
    pub number_in_surah: u32,
    pub surah: SurahRef,
    pub edition: Edition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteQuranData {
    pub number: u32,
    pub surahs: Vec<SurahData>,
    pub edition: Edition,
}

async fn fetch_json<T: serde::de::DeserializeOwned>(
    url: &str,
    error_context: &str,
    max_bytes: usize,
) -> Result<T, String> {
    let response = get_with_timeout(url, error_context).await?;
    if !response.status().is_success() {
        return Err(format!("API error: {}", response.status()));
    }
    let wrapper: serde_json::Value = read_response_json_bounded(response, max_bytes)
        .await
        .map_err(|e| format!("Failed to parse response: {}", e))?;
    let code = wrapper
        .get("code")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if code != 200 {
        let status = wrapper
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown error");
        return Err(format!("API error ({}): {}", code, status));
    }
    let data_field = wrapper.get("data").cloned().unwrap_or(wrapper);
    serde_json::from_value(data_field)
        .map_err(|e| format!("Failed to parse {}: {}", error_context, e))
}

pub async fn fetch_editions() -> Result<Vec<Edition>, String> {
    fetch_json(
        &format!("{}/edition?format=text", QURAN_API_BASE),
        "editions",
        MAX_CATALOG_BYTES,
    )
    .await
}

pub async fn fetch_audio_editions() -> Result<Vec<Edition>, String> {
    fetch_json(
        &format!("{}/edition?format=audio", QURAN_API_BASE),
        "audio editions",
        MAX_CATALOG_BYTES,
    )
    .await
}

pub async fn fetch_surah_list() -> Result<Vec<SurahRef>, String> {
    fetch_json(
        &format!("{}/surah", QURAN_API_BASE),
        "surah list",
        MAX_CATALOG_BYTES,
    )
    .await
}

pub async fn fetch_surah_multi(
    number: u32,
    editions: &[&str],
) -> Result<Vec<SurahData>, String> {
    if !(1..=114).contains(&number) {
        return Err(format!("Invalid surah number: {number}"));
    }
    if editions.is_empty() {
        return Err("At least one edition is required".to_string());
    }
    for edition in editions {
        validate_quran_edition_segment(edition, "edition")?;
    }
    let editions_str = editions.join(",");
    let url = format!(
        "{}/surah/{}/editions/{}",
        QURAN_API_BASE,
        number,
        urlencoding::encode(&editions_str),
    );
    fetch_json(&url, "surah multi-edition", MAX_SURAH_BYTES).await
}

pub async fn fetch_search(
    query: &str,
    surah: &str,
    edition: &str,
) -> Result<SearchData, String> {
    let query = validate_quran_search_query(query)?;
    let surah = validate_quran_surah_param(surah)?;
    let edition = validate_quran_edition_segment(edition, "edition")?;
    let url = format!(
        "{}/search/{}/{}/{}",
        QURAN_API_BASE,
        urlencoding::encode(query),
        surah,
        urlencoding::encode(edition),
    );
    fetch_json(&url, "search", MAX_SURAH_BYTES).await
}

pub async fn fetch_complete_quran(edition: &str) -> Result<CompleteQuranData, String> {
    let edition = validate_quran_edition_segment(edition, "edition")?;
    let url = format!(
        "{}/quran/{}",
        QURAN_API_BASE,
        urlencoding::encode(edition),
    );
    fetch_json(&url, "complete quran", MAX_COMPLETE_QURAN_BYTES).await
}

pub fn try_get_audio_url(reciter: &str, ayah_number: u32) -> Result<String, String> {
    let reciter = validate_quran_edition_segment(reciter, "reciter")?;
    Ok(format!(
        "https://cdn.islamic.network/quran/audio/128/{}/{}.mp3",
        urlencoding::encode(reciter),
        ayah_number
    ))
}

pub fn get_audio_url(reciter: &str, ayah_number: u32) -> String {
    try_get_audio_url(reciter, ayah_number).unwrap_or_default()
}

pub fn format_ayah_reference(
    surah_name: &str,
    ayah_in_surah: u32,
    edition: &str,
) -> String {
    format!("{} {} ({})", surah_name, ayah_in_surah, edition)
}

pub fn get_nostr_blue_quran_url(surah: u32, ayah: u32) -> String {
    format!("https://nostr.blue/quran/{}/{}", surah, ayah)
}

pub const DEFAULT_ARABIC_EDITION: &str = "quran-uthmani";
pub const DEFAULT_TRANSLATION_EDITION: &str = "en.asad";
pub const DEFAULT_AUDIO_RECITER: &str = "ar.alafasy";

pub const RECOMMENDED_TRANSLATIONS: &[&str] = &[
    "en.asad",
    "en.sahih",
    "en.pickthall",
    "en.yusufali",
    "en.hilali",
];

pub fn sort_editions_by_priority(
    editions: Vec<Edition>,
    favorites: &[String],
) -> Vec<Edition> {
    let mut result = editions;
    result.sort_by(|a, b| {
        let a_fav = favorites.iter().position(|f| f == &a.identifier);
        let b_fav = favorites.iter().position(|f| f == &b.identifier);
        let a_rec = RECOMMENDED_TRANSLATIONS
            .iter()
            .position(|&x| x == a.identifier);
        let b_rec = RECOMMENDED_TRANSLATIONS
            .iter()
            .position(|&x| x == b.identifier);
        let a_rank = a_fav.map(|p| (0, p)).or_else(|| a_rec.map(|p| (1, p)));
        let b_rank = b_fav.map(|p| (0, p)).or_else(|| b_rec.map(|p| (1, p)));
        match (a_rank, b_rank) {
            (Some(ar), Some(br)) => ar.cmp(&br),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.english_name.cmp(&b.english_name),
        }
    });
    result
}

pub fn group_editions_by_language(editions: &[Edition]) -> BTreeMap<String, Vec<Edition>> {
    let mut groups: BTreeMap<String, Vec<Edition>> = BTreeMap::new();
    for e in editions {
        let lang = e.language.clone();
        groups.entry(lang).or_default().push(e.clone());
    }
    groups
}

pub fn filter_translations(editions: &[Edition]) -> Vec<Edition> {
    editions
        .iter()
        .filter(|e| e.edition_type == "translation" && e.format == "text")
        .cloned()
        .collect()
}

pub fn build_surah_from_offline(
    complete: &CompleteQuranData,
    surah_number: u32,
) -> Option<SurahData> {
    complete.surahs.iter().find(|s| s.number == surah_number).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sajda_bool_false() {
        let info = SajdaInfo::Bool(false);
        assert!(!info.is_sajda());
        assert!(!info.is_obligatory());
    }

    #[test]
    fn sajda_bool_true() {
        let info = SajdaInfo::Bool(true);
        assert!(info.is_sajda());
        assert!(!info.is_obligatory());
    }

    #[test]
    fn sajda_object_obligatory() {
        let info = SajdaInfo::Object {
            id: 10,
            recommended: false,
            obligatory: true,
        };
        assert!(info.is_sajda());
        assert!(info.is_obligatory());
    }

    #[test]
    fn audio_url_format() {
        let url = get_audio_url("ar.alafasy", 262);
        assert_eq!(
            url,
            "https://cdn.islamic.network/quran/audio/128/ar.alafasy/262.mp3"
        );
    }

    #[test]
    fn nostr_blue_url_format() {
        let url = get_nostr_blue_quran_url(2, 255);
        assert_eq!(url, "https://nostr.blue/quran/2/255");
    }

    #[test]
    fn filter_translations_excludes_quran_type() {
        let editions = vec![
            Edition {
                identifier: "quran-uthmani".into(),
                language: "ar".into(),
                name: "Uthmani".into(),
                english_name: "Uthmani".into(),
                format: "text".into(),
                edition_type: "quran".into(),
                direction: Some("rtl".into()),
            },
            Edition {
                identifier: "en.asad".into(),
                language: "en".into(),
                name: "Asad".into(),
                english_name: "Muhammad Asad".into(),
                format: "text".into(),
                edition_type: "translation".into(),
                direction: Some("ltr".into()),
            },
        ];
        let filtered = filter_translations(&editions);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].identifier, "en.asad");
    }

    #[test]
    fn validates_surah_reciter_edition_and_search_query_segments() {
        assert_eq!(validate_quran_surah_param("all").unwrap(), "all");
        assert_eq!(validate_quran_surah_param("1").unwrap(), "1");
        assert_eq!(validate_quran_surah_param("114").unwrap(), "114");
        for bad_surah in ["", "0", "01", "115", "../1", "all/..", "1?x=2", "1#f", "-1"] {
            assert!(
                validate_quran_surah_param(bad_surah).is_err(),
                "surah param must be rejected: {bad_surah:?}"
            );
        }

        assert!(try_get_audio_url("ar.alafasy", 262).is_ok());
        for bad_reciter in ["", ".", "..", "../evil", "ar/alafasy", "ar?x=1", "ar#1", "ar\n"] {
            assert!(
                try_get_audio_url(bad_reciter, 1).is_err(),
                "reciter must be rejected: {bad_reciter:?}"
            );
            assert_eq!(get_audio_url(bad_reciter, 1), "");
        }

        assert!(validate_quran_edition_segment("en.asad", "edition").is_ok());
        assert!(validate_quran_edition_segment("en.asad,en.sahih", "edition").is_err());
        assert!(validate_quran_edition_segment("..", "edition").is_err());

        assert!(validate_quran_search_query("mercy").is_ok());
        assert!(validate_quran_search_query("..").is_err());
        assert!(validate_quran_search_query(".").is_err());
        assert!(validate_quran_search_query("").is_err());
        assert!(validate_quran_search_query("a\x00b").is_err());
    }
}
