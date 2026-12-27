use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};

/// Bundled URLs for `assets/data/emoji-catalog.json` and
/// `assets/data/emoji-subdivisions.json`, registered once at app startup from
/// the root binary crate (where `asset!("/assets/data/...")` resolves against
/// the repo root).
static EMOJI_ASSET_URLS: LazyLock<Mutex<Option<(String, String)>>> =
    LazyLock::new(|| Mutex::new(None));

/// Register the hashed bundled URLs for the lazy emoji catalog & subdivisions
/// JSON assets (called once from root `lifecycle_wiring::register_all()`).
pub fn register_emoji_asset_urls(catalog_url: String, subdivisions_url: String) {
    *EMOJI_ASSET_URLS.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((catalog_url, subdivisions_url));
}

fn emoji_asset_urls() -> (String, String) {
    EMOJI_ASSET_URLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| {
            (
                "/assets/data/emoji-catalog.json".to_string(),
                "/assets/data/emoji-subdivisions.json".to_string(),
            )
        })
}

const CLDR_CATEGORY_LABELS: [&str; 9] = [
    "Smileys & Emotion",
    "People & Body",
    "Animals & Nature",
    "Food & Drink",
    "Travel & Places",
    "Activities",
    "Objects",
    "Symbols",
    "Flags",
];

#[derive(Clone, Debug, PartialEq)]
pub struct SubdivisionEntry {
    pub code: String,
    /// CLDR English name, e.g. `"Kentucky"`.
    pub name: String,
    /// Containment depth: 1 = direct child of the country.
    pub depth: u8,
}

/// Parse the compact JSON format `[[code, name, depth], ...]` emitted by
/// `scripts/gen-subdivisions.py`.
pub fn parse_subdivisions_json(json: &str) -> Result<Vec<SubdivisionEntry>, String> {
    let raw: Vec<(String, String, u8)> = serde_json::from_str(json)
        .map_err(|e| format!("Failed to parse emoji subdivisions JSON: {e}"))?;
    let mut entries = Vec::with_capacity(raw.len());
    for (code, name, depth) in raw {
        if code.len() < 3
            || !code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(format!("Invalid subdivision code in dataset: {code:?}"));
        }
        entries.push(SubdivisionEntry { code, name, depth });
    }
    Ok(entries)
}

#[derive(Clone, Debug, PartialEq)]
pub struct NativeEmojiEntry {
    pub glyph: String,
    pub name: String,
    pub group: &'static str,
    /// GitHub (gemoji) shortcodes, e.g. `["laughing", "satisfied"]` for 😆.
    /// Subdivision flags carry `["us-ky", "usky", "ky"]`-style aliases.
    pub shortcodes: Vec<String>,
    /// Whether this emoji has skin-tone variants (6 for single-person emoji,
    /// up to 26 for couples like 👩‍❤️‍👨).
    pub has_tones: bool,
    /// ISO 3166-2 subdivision flag (emoji tag sequence like 🏴󠁵󠁳󠁫󠁹󠁿) rather
    /// than a base RGI emoji. Drives search tie-breaks (countries rank above
    /// subdivisions) and the fallback text label.
    pub is_subdivision: bool,
    /// Containment depth (1 = direct child of the country, 2 = child of a
    /// subdivision). Used as a search tie-break so states rank above their
    /// counties (e.g. "york" → New York before North Yorkshire).
    pub depth: u8,
    /// Human-readable ISO code ("US-KY") rendered under the glyph on
    /// platforms whose emoji font cannot display subdivision tag sequences.
    pub label: Option<String>,
}

type RawCatalogCategory = Vec<serde_json::Value>;

struct ParsedBaseCatalog {
    categories: Vec<(String, Vec<NativeEmojiEntry>)>,
    tone_variants: HashMap<String, Vec<String>>,
    emoji_names: HashMap<String, String>,
}

fn parse_base_catalog_json(json: &str) -> Result<ParsedBaseCatalog, String> {
    let raw_cats: Vec<RawCatalogCategory> = serde_json::from_str(json)
        .map_err(|e| format!("Failed to parse emoji catalog JSON: {e}"))?;
    if raw_cats.len() != CLDR_CATEGORY_LABELS.len() {
        return Err(format!(
            "Expected {} CLDR emoji categories, got {}",
            CLDR_CATEGORY_LABELS.len(),
            raw_cats.len()
        ));
    }

    let mut categories = Vec::with_capacity(CLDR_CATEGORY_LABELS.len());
    let mut tone_variants: HashMap<String, Vec<String>> = HashMap::new();
    let mut emoji_names: HashMap<String, String> = HashMap::new();

    for (cat_idx, raw_items) in raw_cats.into_iter().enumerate() {
        let group = CLDR_CATEGORY_LABELS[cat_idx];
        let mut items = Vec::with_capacity(raw_items.len());
        for raw in raw_items {
            let Some(arr) = raw.as_array() else {
                continue;
            };
            let Some(glyph) = arr.first().and_then(|v| v.as_str()).map(str::to_string) else {
                continue;
            };
            let Some(name) = arr.get(1).and_then(|v| v.as_str()).map(str::to_string) else {
                continue;
            };
            let mut shortcodes: Vec<String> = arr
                .get(2)
                .and_then(|v| v.as_array())
                .map(|vals| {
                    vals.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            // Derive ISO-2 alias for regional-indicator country flags so
            // queries like "ca" exact-match 🇨🇦 consistently.
            if cat_idx == 8
                && let Some(country) = country_code_from_flag_glyph(&glyph)
                && !shortcodes.iter().any(|code| code == &country)
            {
                shortcodes.push(country);
            }

            emoji_names.insert(glyph.clone(), name.clone());

            let mut has_tones = false;
            if let Some(raw_tones) = arr.get(3).and_then(|v| v.as_array()) {
                let mut glyphs = Vec::with_capacity(raw_tones.len());
                for pair in raw_tones {
                    if let Some(pair_arr) = pair.as_array()
                        && let (Some(tg), Some(tn)) = (
                            pair_arr.first().and_then(|v| v.as_str()),
                            pair_arr.get(1).and_then(|v| v.as_str()),
                        )
                    {
                        glyphs.push(tg.to_string());
                        emoji_names.insert(tg.to_string(), tn.to_string());
                    }
                }
                if !glyphs.is_empty() {
                    has_tones = true;
                    tone_variants.insert(glyph.clone(), glyphs);
                }
            }

            items.push(NativeEmojiEntry {
                glyph,
                name,
                group,
                shortcodes,
                has_tones,
                is_subdivision: false,
                depth: 0,
                label: None,
            });
        }
        categories.push((group.to_string(), items));
    }

    Ok(ParsedBaseCatalog {
        categories,
        tone_variants,
        emoji_names,
    })
}

/// Build an emoji tag-sequence flag glyph for an ISO 3166-2 subdivision code
/// (e.g. `"usky"` → 🏴󠁵󠁳󠁫󠁹󠁿): U+1F3F4 black flag, one tag character per ASCII
/// codepoint (U+E0000 + byte), terminated by U+E007F cancel tag.
pub fn subdivision_flag_glyph(code: &str) -> String {
    const CANCEL_TAG: char = '\u{E007F}';
    let mut glyph = String::with_capacity(4 * (code.len() + 2));
    glyph.push('\u{1F3F4}');
    for byte in code.bytes() {
        debug_assert!(
            byte.is_ascii_lowercase() || byte.is_ascii_digit(),
            "subdivision codes are lowercase ASCII"
        );
        glyph.push(char::from_u32(0xE0000 + u32::from(byte)).expect("valid tag character"));
    }
    glyph.push(CANCEL_TAG);
    glyph
}

/// Decode a two-regional-indicator country-flag glyph (🇺🇸) into its lowercase
/// ISO 3166-1 alpha-2 code ("us"). Returns `None` for any other glyph shape.
fn country_code_from_flag_glyph(glyph: &str) -> Option<String> {
    let mut chars = glyph.chars();
    let mut code = String::new();
    for _ in 0..2 {
        let indicator = chars.next()?;
        let value = indicator as u32;
        if !(0x1F1E6..=0x1F1FF).contains(&value) {
            return None;
        }
        code.push(char::from(
            b'a' + u8::try_from(value - 0x1F1E6).expect("regional indicator"),
        ));
    }
    if chars.next().is_some() {
        return None;
    }
    Some(code)
}

fn entry_for_subdivision(sub: &SubdivisionEntry) -> NativeEmojiEntry {
    let country = &sub.code[..2];
    let segment = &sub.code[2..];
    NativeEmojiEntry {
        glyph: subdivision_flag_glyph(&sub.code),
        name: format!("flag: {}", sub.name),
        group: "Flags",
        shortcodes: vec![
            format!("{country}-{segment}"),
            sub.code.clone(),
            segment.to_string(),
        ],
        has_tones: false,
        is_subdivision: true,
        depth: sub.depth,
        label: Some(format!("{}-{}", country.to_uppercase(), segment.to_uppercase())),
    }
}

/// Group subdivision entries by their parent country, preserving the
/// generator's within-country order (territory tails last, shallower
/// containment depth first, then alphabetical by name).
fn subdivisions_by_country(
    subdivisions: &[SubdivisionEntry],
) -> HashMap<String, Vec<NativeEmojiEntry>> {
    let mut map: HashMap<String, Vec<NativeEmojiEntry>> = HashMap::new();
    for sub in subdivisions {
        map.entry(sub.code[..2].to_string())
            .or_default()
            .push(entry_for_subdivision(sub));
    }
    map
}

/// Interleave each country's subdivisions directly after its flag in the
/// Flags category: a flat, top-down distribution (US flag → US states → DC).
fn flags_with_subdivisions(
    base_flags: Vec<NativeEmojiEntry>,
    subdivisions: &[SubdivisionEntry],
) -> Vec<NativeEmojiEntry> {
    let by_country = subdivisions_by_country(subdivisions);
    let mut out = Vec::with_capacity(base_flags.len() + subdivisions.len());
    for entry in base_flags {
        let country = country_code_from_flag_glyph(&entry.glyph);
        out.push(entry);
        if let Some(country) = country
            && let Some(subs) = by_country.get(&country)
        {
            out.extend(subs.iter().cloned());
        }
    }
    out
}

/// Empty nine-category placeholder returned synchronously before the lazy
/// JSON catalog finishes loading (preserves 9-element indexing invariant).
static EMPTY_NATIVE_EMOJI_CATEGORIES: LazyLock<Vec<(String, Vec<NativeEmojiEntry>)>> =
    LazyLock::new(|| {
        CLDR_CATEGORY_LABELS
            .iter()
            .map(|&label| (label.to_string(), Vec::new()))
            .collect()
    });

struct FullEmojiCatalog {
    categories: Vec<(String, Vec<NativeEmojiEntry>)>,
    all_emojis: Vec<NativeEmojiEntry>,
    canonical_subdivisions: Vec<NativeEmojiEntry>,
    subdivision_index: HashMap<String, usize>,
    tone_variants: HashMap<String, Vec<String>>,
    emoji_names: HashMap<String, String>,
}

impl FullEmojiCatalog {
    fn build(base: ParsedBaseCatalog, subdivisions: &[SubdivisionEntry]) -> Self {
        let mut categories = base.categories;
        if let Some(flags) = categories.last_mut() {
            debug_assert_eq!(flags.0, "Flags", "Flags must be the last CLDR group");
            let base_flags = std::mem::take(&mut flags.1);
            flags.1 = flags_with_subdivisions(base_flags, subdivisions);
        }
        let all_emojis: Vec<NativeEmojiEntry> = categories
            .iter()
            .flat_map(|(_, items)| items.iter().cloned())
            .collect();
        let canonical_subdivisions: Vec<NativeEmojiEntry> = categories[8]
            .1
            .iter()
            .filter(|entry| entry.is_subdivision)
            .cloned()
            .collect();
        let subdivision_index: HashMap<String, usize> = canonical_subdivisions
            .iter()
            .enumerate()
            .map(|(idx, entry)| (entry.glyph.clone(), idx))
            .collect();
        Self {
            categories,
            all_emojis,
            canonical_subdivisions,
            subdivision_index,
            tone_variants: base.tone_variants,
            emoji_names: base.emoji_names,
        }
    }
}

static FULL_CATALOG: OnceLock<FullEmojiCatalog> = OnceLock::new();

/// Whether the lazy emoji catalog (base + subdivisions) has already been loaded.
pub fn is_subdivisions_loaded() -> bool {
    FULL_CATALOG.get().is_some()
}

/// Lazily load and cache `assets/data/emoji-catalog.json` and
/// `assets/data/emoji-subdivisions.json` concurrently on first emoji-picker open.
pub async fn ensure_subdivisions_loaded() -> bool {
    if FULL_CATALOG.get().is_some() {
        return true;
    }
    let (catalog_url, subs_url) = emoji_asset_urls();
    let (catalog_res, subs_res) = futures::future::join(
        crate::platform::dom::read_bundled_text_asset(&catalog_url),
        crate::platform::dom::read_bundled_text_asset(&subs_url),
    )
    .await;

    let base = match catalog_res {
        Ok(json) => match parse_base_catalog_json(&json) {
            Ok(parsed) => parsed,
            Err(e) => {
                log::warn!("{e}");
                return false;
            }
        },
        Err(e) => {
            log::warn!("Failed to load emoji catalog asset ({catalog_url}): {e}");
            return false;
        }
    };

    let subdivisions = match subs_res {
        Ok(json) => match parse_subdivisions_json(&json) {
            Ok(entries) => entries,
            Err(e) => {
                log::warn!("{e}");
                Vec::new()
            }
        },
        Err(e) => {
            log::warn!("Failed to load emoji subdivisions asset ({subs_url}): {e}");
            Vec::new()
        }
    };

    let catalog = FullEmojiCatalog::build(base, &subdivisions);
    let _ = FULL_CATALOG.set(catalog);
    true
}

/// The nine standard CLDR categories in display order.
pub fn native_emoji_categories() -> &'static [(String, Vec<NativeEmojiEntry>)] {
    FULL_CATALOG
        .get()
        .map(|c| c.categories.as_slice())
        .unwrap_or_else(|| EMPTY_NATIVE_EMOJI_CATEGORIES.as_slice())
}

/// All native emojis currently loaded (empty before first open; 6,947 once loaded).
pub fn all_native_emojis() -> &'static [NativeEmojiEntry] {
    FULL_CATALOG
        .get()
        .map(|c| c.all_emojis.as_slice())
        .unwrap_or(&[])
}

/// Subdivision entries in canonical interleaved order (empty until loaded).
pub fn canonical_subdivisions() -> &'static [NativeEmojiEntry] {
    FULL_CATALOG
        .get()
        .map(|c| c.canonical_subdivisions.as_slice())
        .unwrap_or(&[])
}

/// Reverse index: subdivision glyph → position in `canonical_subdivisions()`.
pub fn subdivision_index() -> Option<&'static HashMap<String, usize>> {
    FULL_CATALOG.get().map(|c| &c.subdivision_index)
}

/// All skin-tone variants for a base emoji glyph (base first), or empty when none.
pub fn skin_tone_variants(glyph: &str) -> Vec<String> {
    FULL_CATALOG
        .get()
        .and_then(|c| c.tone_variants.get(glyph))
        .cloned()
        .unwrap_or_default()
}

/// Look up the CLDR display name for any loaded base or skin-tone emoji glyph.
pub fn emoji_display_name(glyph: &str) -> Option<&'static str> {
    FULL_CATALOG
        .get()
        .and_then(|c| c.emoji_names.get(glyph))
        .map(String::as_str)
}

#[cfg(test)]
pub(super) fn init_subdivisions_for_test() -> usize {
    use std::path::Path;
    static TEST_COUNT: OnceLock<usize> = OnceLock::new();
    *TEST_COUNT.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cat_path = root.join("assets/data/emoji-catalog.json");
        let cat_json = std::fs::read_to_string(&cat_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", cat_path.display()));
        let base = parse_base_catalog_json(&cat_json).expect("valid emoji catalog JSON");

        let sub_path = root.join("assets/data/emoji-subdivisions.json");
        let sub_json = std::fs::read_to_string(&sub_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", sub_path.display()));
        let entries = parse_subdivisions_json(&sub_json).expect("valid subdivisions JSON");
        let count = entries.len();
        let _ = FULL_CATALOG.set(FullEmojiCatalog::build(base, &entries));
        count
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Unicode 18.0 ships 1,923 base emoji; assert a stable range.
    #[test]
    fn native_emoji_count_reflects_modern_unicode() {
        let sub_count = init_subdivisions_for_test();
        assert_eq!(sub_count, 5_024, "expected 5,024 CLDR subdivisions");
        let all = all_native_emojis();
        let base = all.iter().filter(|e| !e.is_subdivision).count();
        assert!(
            (1_900..=2_000).contains(&base),
            "expected ~1,923 base emoji (Unicode 18), got {base}"
        );
        let subdivisions = all.iter().filter(|e| e.is_subdivision).count();
        assert_eq!(subdivisions, sub_count);
    }

    #[test]
    fn nine_standard_categories_in_cldr_order() {
        init_subdivisions_for_test();
        let cats = native_emoji_categories();
        assert_eq!(cats.len(), 9);
        assert_eq!(cats[0].0, "Smileys & Emotion");
        assert_eq!(cats[1].0, "People & Body");
        assert_eq!(cats[8].0, "Flags");
    }

    #[test]
    fn categories_partition_all_emojis() {
        init_subdivisions_for_test();
        let total: usize = native_emoji_categories().iter().map(|(_, e)| e.len()).sum();
        assert_eq!(total, all_native_emojis().len());
    }

    #[test]
    fn post_unicode_13_1_emoji_present() {
        init_subdivisions_for_test();
        let all = all_native_emojis();
        for glyph in ["🪫", "🫨", "🪽", "🫩", "🫪"] {
            assert!(
                all.iter().any(|e| e.glyph == glyph),
                "{glyph} missing from native emoji dataset"
            );
        }
    }

    #[test]
    fn grid_contains_no_skin_tone_variants() {
        init_subdivisions_for_test();
        assert!(
            all_native_emojis()
                .iter()
                .all(|e| !e.name.contains("skin tone")),
            "skin-tone variants leaked into the base grid"
        );
    }

    #[test]
    fn glyphs_are_unique() {
        init_subdivisions_for_test();
        let all = all_native_emojis();
        let unique: HashSet<&str> = all.iter().map(|e| e.glyph.as_str()).collect();
        assert_eq!(unique.len(), all.len());
    }

    #[test]
    fn skin_tone_submenu_lookup_round_trips() {
        init_subdivisions_for_test();
        let tones = skin_tone_variants("👍");
        assert_eq!(tones, ["👍", "👍🏻", "👍🏼", "👍🏽", "👍🏾", "👍🏿"]);
        assert_eq!(emoji_display_name("👍🏽"), Some("thumbs up: medium skin tone"));
    }

    #[test]
    fn subdivision_glyph_builder_matches_rgi_sequences() {
        init_subdivisions_for_test();
        for (code, name) in [
            ("gbeng", "flag: England"),
            ("gbsct", "flag: Scotland"),
            ("gbwls", "flag: Wales"),
        ] {
            let glyph = subdivision_flag_glyph(code);
            assert_eq!(
                emoji_display_name(&glyph),
                Some(name),
                "{code} glyph should resolve in the emoji catalog"
            );
        }
        assert_eq!(
            subdivision_flag_glyph("usky"),
            "\u{1F3F4}\u{E0075}\u{E0073}\u{E006B}\u{E0079}\u{E007F}"
        );
        assert_eq!(
            subdivision_flag_glyph("jp13"),
            "\u{1F3F4}\u{E006A}\u{E0070}\u{E0031}\u{E0033}\u{E007F}"
        );
    }

    #[test]
    fn country_code_decoding() {
        assert_eq!(country_code_from_flag_glyph("🇺🇸").as_deref(), Some("us"));
        assert_eq!(country_code_from_flag_glyph("🇬🇧").as_deref(), Some("gb"));
        assert_eq!(country_code_from_flag_glyph("🏁"), None);
        assert_eq!(country_code_from_flag_glyph("🏴"), None);
        assert_eq!(country_code_from_flag_glyph("🏴󠁧󠁢󠁥󠁮󠁧󠁿"), None);
    }
}
