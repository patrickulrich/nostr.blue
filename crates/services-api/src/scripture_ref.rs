//! Canonical scripture book metadata, direct reference jumping (`John 3:16`,
//! `1 Cor 13:4-7`, `2:255`), and deterministic Quran Daily Ayah rotation.

use crate::bible_datasets::{days_since_epoch, hash_verse_of_the_day_key};

/// Canonical metadata for a Bible book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BibleBookMeta {
    pub id: &'static str,
    pub common_name: &'static str,
    pub chapters: u32,
    pub aliases: &'static [&'static str],
}

/// All 66 canonical Bible books in standard USFM ID order, with aliases for
/// natural reference parsing (including alternate abbreviations such as `SOS`,
/// `EZE`, `JOE`, `NAH` returned by some cross-ref tables).
pub const CANONICAL_BIBLE_BOOKS: &[BibleBookMeta] = &[
    BibleBookMeta { id: "GEN", common_name: "Genesis", chapters: 50, aliases: &["gen", "ge", "gn", "genesis"] },
    BibleBookMeta { id: "EXO", common_name: "Exodus", chapters: 40, aliases: &["exo", "ex", "exod", "exodus"] },
    BibleBookMeta { id: "LEV", common_name: "Leviticus", chapters: 27, aliases: &["lev", "le", "lv", "leviticus"] },
    BibleBookMeta { id: "NUM", common_name: "Numbers", chapters: 36, aliases: &["num", "nu", "nm", "nb", "numbers"] },
    BibleBookMeta { id: "DEU", common_name: "Deuteronomy", chapters: 34, aliases: &["deu", "deut", "dt", "deuteronomy"] },
    BibleBookMeta { id: "JOS", common_name: "Joshua", chapters: 24, aliases: &["jos", "josh", "joshua"] },
    BibleBookMeta { id: "JDG", common_name: "Judges", chapters: 21, aliases: &["jdg", "judg", "jg", "judges"] },
    BibleBookMeta { id: "RUT", common_name: "Ruth", chapters: 4, aliases: &["rut", "ru", "ruth"] },
    BibleBookMeta { id: "1SA", common_name: "1 Samuel", chapters: 31, aliases: &["1sa", "1sam", "1 sam", "1 samuel", "i samuel", "i sam"] },
    BibleBookMeta { id: "2SA", common_name: "2 Samuel", chapters: 24, aliases: &["2sa", "2sam", "2 sam", "2 samuel", "ii samuel", "ii sam"] },
    BibleBookMeta { id: "1KI", common_name: "1 Kings", chapters: 22, aliases: &["1ki", "1kgs", "1 kgs", "1 kings", "1 king", "i kings"] },
    BibleBookMeta { id: "2KI", common_name: "2 Kings", chapters: 25, aliases: &["2ki", "2kgs", "2 kgs", "2 kings", "2 king", "ii kings"] },
    BibleBookMeta { id: "1CH", common_name: "1 Chronicles", chapters: 29, aliases: &["1ch", "1chr", "1 chr", "1 chron", "1 chronicles", "i chronicles"] },
    BibleBookMeta { id: "2CH", common_name: "2 Chronicles", chapters: 36, aliases: &["2ch", "2chr", "2 chr", "2 chron", "2 chronicles", "ii chronicles"] },
    BibleBookMeta { id: "EZR", common_name: "Ezra", chapters: 10, aliases: &["ezr", "ezra"] },
    BibleBookMeta { id: "NEH", common_name: "Nehemiah", chapters: 13, aliases: &["neh", "ne", "nehemiah"] },
    BibleBookMeta { id: "EST", common_name: "Esther", chapters: 10, aliases: &["est", "esth", "esther"] },
    BibleBookMeta { id: "JOB", common_name: "Job", chapters: 42, aliases: &["job", "jb"] },
    BibleBookMeta { id: "PSA", common_name: "Psalms", chapters: 150, aliases: &["psa", "ps", "psalm", "psalms", "psm"] },
    BibleBookMeta { id: "PRO", common_name: "Proverbs", chapters: 31, aliases: &["pro", "prov", "pr", "prv", "proverbs"] },
    BibleBookMeta { id: "ECC", common_name: "Ecclesiastes", chapters: 12, aliases: &["ecc", "eccl", "eccles", "ecclesiastes", "qoh"] },
    BibleBookMeta { id: "SNG", common_name: "Song of Solomon", chapters: 8, aliases: &["sng", "sos", "song", "song of solomon", "song of songs", "cant", "canticles"] },
    BibleBookMeta { id: "ISA", common_name: "Isaiah", chapters: 66, aliases: &["isa", "is", "isaiah"] },
    BibleBookMeta { id: "JER", common_name: "Jeremiah", chapters: 52, aliases: &["jer", "je", "jr", "jeremiah"] },
    BibleBookMeta { id: "LAM", common_name: "Lamentations", chapters: 5, aliases: &["lam", "la", "lamentations"] },
    BibleBookMeta { id: "EZK", common_name: "Ezekiel", chapters: 48, aliases: &["ezk", "eze", "ezek", "ezekiel"] },
    BibleBookMeta { id: "DAN", common_name: "Daniel", chapters: 12, aliases: &["dan", "da", "dn", "daniel"] },
    BibleBookMeta { id: "HOS", common_name: "Hosea", chapters: 14, aliases: &["hos", "ho", "hosea"] },
    BibleBookMeta { id: "JOL", common_name: "Joel", chapters: 3, aliases: &["jol", "joe", "jl", "joel"] },
    BibleBookMeta { id: "AMO", common_name: "Amos", chapters: 9, aliases: &["amo", "am", "amos"] },
    BibleBookMeta { id: "OBA", common_name: "Obadiah", chapters: 1, aliases: &["oba", "ob", "obad", "obadiah"] },
    BibleBookMeta { id: "JON", common_name: "Jonah", chapters: 4, aliases: &["jon", "jnh", "jonah"] },
    BibleBookMeta { id: "MIC", common_name: "Micah", chapters: 7, aliases: &["mic", "mi", "micah"] },
    BibleBookMeta { id: "NAM", common_name: "Nahum", chapters: 3, aliases: &["nam", "nah", "na", "nahum"] },
    BibleBookMeta { id: "HAB", common_name: "Habakkuk", chapters: 3, aliases: &["hab", "hb", "habakkuk"] },
    BibleBookMeta { id: "ZEP", common_name: "Zephaniah", chapters: 3, aliases: &["zep", "zeph", "zp", "zephaniah"] },
    BibleBookMeta { id: "HAG", common_name: "Haggai", chapters: 2, aliases: &["hag", "hg", "haggai"] },
    BibleBookMeta { id: "ZEC", common_name: "Zechariah", chapters: 14, aliases: &["zec", "zech", "zc", "zechariah"] },
    BibleBookMeta { id: "MAL", common_name: "Malachi", chapters: 4, aliases: &["mal", "ml", "malachi"] },
    BibleBookMeta { id: "MAT", common_name: "Matthew", chapters: 28, aliases: &["mat", "matt", "mt", "matthew"] },
    BibleBookMeta { id: "MRK", common_name: "Mark", chapters: 16, aliases: &["mrk", "mk", "mar", "mark"] },
    BibleBookMeta { id: "LUK", common_name: "Luke", chapters: 24, aliases: &["luk", "lk", "lu", "luke"] },
    BibleBookMeta { id: "JHN", common_name: "John", chapters: 21, aliases: &["jhn", "jn", "joh", "john"] },
    BibleBookMeta { id: "ACT", common_name: "Acts", chapters: 28, aliases: &["act", "ac", "acts"] },
    BibleBookMeta { id: "ROM", common_name: "Romans", chapters: 16, aliases: &["rom", "ro", "rm", "romans"] },
    BibleBookMeta { id: "1CO", common_name: "1 Corinthians", chapters: 16, aliases: &["1co", "1cor", "1 cor", "1 corinthians", "i corinthians", "i cor"] },
    BibleBookMeta { id: "2CO", common_name: "2 Corinthians", chapters: 13, aliases: &["2co", "2cor", "2 cor", "2 corinthians", "ii corinthians", "ii cor"] },
    BibleBookMeta { id: "GAL", common_name: "Galatians", chapters: 6, aliases: &["gal", "ga", "galatians"] },
    BibleBookMeta { id: "EPH", common_name: "Ephesians", chapters: 6, aliases: &["eph", "ephes", "ephesians"] },
    BibleBookMeta { id: "PHP", common_name: "Philippians", chapters: 4, aliases: &["php", "phil", "pp", "philippians"] },
    BibleBookMeta { id: "COL", common_name: "Colossians", chapters: 4, aliases: &["col", "colossians"] },
    BibleBookMeta { id: "1TH", common_name: "1 Thessalonians", chapters: 5, aliases: &["1th", "1thes", "1thess", "1 thes", "1 thess", "1 thessalonians", "i thessalonians"] },
    BibleBookMeta { id: "2TH", common_name: "2 Thessalonians", chapters: 3, aliases: &["2th", "2thes", "2thess", "2 thes", "2 thess", "2 thessalonians", "ii thessalonians"] },
    BibleBookMeta { id: "1TI", common_name: "1 Timothy", chapters: 6, aliases: &["1ti", "1tim", "1 tim", "1 timothy", "i timothy"] },
    BibleBookMeta { id: "2TI", common_name: "2 Timothy", chapters: 4, aliases: &["2ti", "2tim", "2 tim", "2 timothy", "ii timothy"] },
    BibleBookMeta { id: "TIT", common_name: "Titus", chapters: 3, aliases: &["tit", "ti", "titus"] },
    BibleBookMeta { id: "PHM", common_name: "Philemon", chapters: 1, aliases: &["phm", "phlm", "philemon"] },
    BibleBookMeta { id: "HEB", common_name: "Hebrews", chapters: 13, aliases: &["heb", "hebrews"] },
    BibleBookMeta { id: "JAS", common_name: "James", chapters: 5, aliases: &["jas", "jam", "jm", "james"] },
    BibleBookMeta { id: "1PE", common_name: "1 Peter", chapters: 5, aliases: &["1pe", "1pet", "1 pet", "1 peter", "i peter"] },
    BibleBookMeta { id: "2PE", common_name: "2 Peter", chapters: 3, aliases: &["2pe", "2pet", "2 pet", "2 peter", "ii peter"] },
    BibleBookMeta { id: "1JN", common_name: "1 John", chapters: 5, aliases: &["1jn", "1jhn", "1 jn", "1 john", "i john"] },
    BibleBookMeta { id: "2JN", common_name: "2 John", chapters: 1, aliases: &["2jn", "2jhn", "2 jn", "2 john", "ii john"] },
    BibleBookMeta { id: "3JN", common_name: "3 John", chapters: 1, aliases: &["3jn", "3jhn", "3 jn", "3 john", "iii john"] },
    BibleBookMeta { id: "JUD", common_name: "Jude", chapters: 1, aliases: &["jud", "jude"] },
    BibleBookMeta { id: "REV", common_name: "Revelation", chapters: 22, aliases: &["rev", "re", "rv", "revelation", "revelations"] },
];

/// Look up canonical USFM book metadata by ID or alias (case-insensitive).
pub fn lookup_bible_book(query: &str) -> Option<&'static BibleBookMeta> {
    let normalized = query
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        return None;
    }
    CANONICAL_BIBLE_BOOKS.iter().find(|meta| {
        meta.id.eq_ignore_ascii_case(&normalized)
            || meta.aliases.iter().any(|&a| a == normalized)
    })
}

/// Human-readable display name for a USFM book ID (falls back to the ID).
pub fn bible_book_display_name(book_id: &str) -> &str {
    lookup_bible_book(book_id)
        .map(|m| m.common_name)
        .unwrap_or(book_id)
}

/// Normalize any known Bible book ID/alias into its canonical USFM 3-letter ID.
pub fn normalize_bible_book_id(book: &str) -> Option<&'static str> {
    lookup_bible_book(book).map(|m| m.id)
}

/// A parsed Bible passage reference (e.g. `John 3:16-18` or `Psalm 23`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBibleRef {
    pub book_id: &'static str,
    pub book_name: &'static str,
    pub chapter: u32,
    pub verse: Option<u32>,
    pub end_verse: Option<u32>,
}

impl ParsedBibleRef {
    pub fn display(&self) -> String {
        match (self.verse, self.end_verse) {
            (Some(v), Some(ev)) if ev > v => format!("{} {}:{v}-{ev}", self.book_name, self.chapter),
            (Some(v), _) => format!("{} {}:{v}", self.book_name, self.chapter),
            (None, _) => format!("{} {}", self.book_name, self.chapter),
        }
    }
}

/// Parse a natural-language Bible reference such as `"John 3:16"`, `"1 Cor 13:4-7"`,
/// `"Ps 23"`, `"JHN 3:16"`, or `"Jude 24"`.
pub fn parse_bible_reference(input: &str) -> Option<ParsedBibleRef> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split off the trailing chapter[:verse[-end]] token(s).
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let last = tokens[tokens.len() - 1];
    let (chapter_str, verse_part) = match last.split_once(':') {
        Some((c, v)) => (c, Some(v)),
        None => (last, None),
    };
    let chapter: u32 = chapter_str.parse().ok()?;
    let book_query = tokens[..tokens.len() - 1].join(" ");
    let book = lookup_bible_book(&book_query)?;

    // Single-chapter books like "Jude 24" allow the number to mean verse 24 of chapter 1.
    let (chapter, verse, end_verse) = if book.chapters == 1 && verse_part.is_none() && chapter > 1 {
        (1, Some(chapter), None)
    } else {
        if chapter == 0 || chapter > book.chapters {
            return None;
        }
        let (v, ev) = match verse_part {
            Some(vp) => {
                if let Some((start_s, end_s)) = vp.split_once('-') {
                    let s = start_s.trim().parse::<u32>().ok()?;
                    let e = end_s.trim().parse::<u32>().ok()?;
                    if s == 0 || e < s {
                        return None;
                    }
                    (Some(s), Some(e))
                } else {
                    let s = vp.trim().parse::<u32>().ok()?;
                    if s == 0 {
                        return None;
                    }
                    (Some(s), None)
                }
            }
            None => (None, None),
        };
        (chapter, v, ev)
    };

    Some(ParsedBibleRef {
        book_id: book.id,
        book_name: book.common_name,
        chapter,
        verse,
        end_verse,
    })
}

// ── Quran Reference Parser & Daily Ayah ────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuranRef {
    pub surah: u32,
    pub ayah: Option<u32>,
    pub end_ayah: Option<u32>,
}

impl ParsedQuranRef {
    pub fn display(&self) -> String {
        match (self.ayah, self.end_ayah) {
            (Some(a), Some(ea)) if ea > a => format!("Surah {}:{a}-{ea}", self.surah),
            (Some(a), _) => format!("Surah {}:{a}", self.surah),
            (None, _) => format!("Surah {}", self.surah),
        }
    }
}

/// Parse Quran references such as `"2:255"`, `"2:255-257"`, `"surah 36"`, `"112"`.
pub fn parse_quran_reference(input: &str) -> Option<ParsedQuranRef> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    let rest = lowered
        .strip_prefix("surah")
        .or_else(|| lowered.strip_prefix("sura"))
        .or_else(|| lowered.strip_prefix("quran"))
        .map(str::trim)
        .unwrap_or(&lowered);

    if let Some((s_str, a_str)) = rest.split_once(':') {
        let surah: u32 = s_str.trim().parse().ok()?;
        if !(1..=114).contains(&surah) {
            return None;
        }
        if let Some((start_s, end_s)) = a_str.split_once('-') {
            let start: u32 = start_s.trim().parse().ok()?;
            let end: u32 = end_s.trim().parse().ok()?;
            if start == 0 || end < start {
                return None;
            }
            Some(ParsedQuranRef {
                surah,
                ayah: Some(start),
                end_ayah: Some(end),
            })
        } else {
            let ayah: u32 = a_str.trim().parse().ok()?;
            if ayah == 0 {
                return None;
            }
            Some(ParsedQuranRef {
                surah,
                ayah: Some(ayah),
                end_ayah: None,
            })
        }
    } else {
        let surah: u32 = rest.parse().ok()?;
        if !(1..=114).contains(&surah) {
            return None;
        }
        Some(ParsedQuranRef {
            surah,
            ayah: None,
            end_ayah: None,
        })
    }
}

/// A curated Quranic Daily Ayah reference for deterministic daily reflection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailyAyahRef {
    pub surah: u32,
    pub ayah: u32,
    pub end_ayah: Option<u32>,
    pub theme: &'static str,
}

pub const CURATED_DAILY_AYAHS: &[DailyAyahRef] = &[
    DailyAyahRef { surah: 1, ayah: 1, end_ayah: Some(7), theme: "Opening & Guidance" },
    DailyAyahRef { surah: 2, ayah: 152, end_ayah: None, theme: "Remembrance & Gratitude" },
    DailyAyahRef { surah: 2, ayah: 153, end_ayah: None, theme: "Patience & Prayer" },
    DailyAyahRef { surah: 2, ayah: 186, end_ayah: None, theme: "Nearness & Supplication" },
    DailyAyahRef { surah: 2, ayah: 255, end_ayah: None, theme: "Ayat al-Kursi" },
    DailyAyahRef { surah: 2, ayah: 286, end_ayah: None, theme: "Mercy & Strength" },
    DailyAyahRef { surah: 3, ayah: 8, end_ayah: None, theme: "Steadfastness" },
    DailyAyahRef { surah: 3, ayah: 139, end_ayah: None, theme: "Courage & Hope" },
    DailyAyahRef { surah: 3, ayah: 159, end_ayah: None, theme: "Gentleness & Trust" },
    DailyAyahRef { surah: 5, ayah: 32, end_ayah: None, theme: "Sanctity of Life" },
    DailyAyahRef { surah: 6, ayah: 59, end_ayah: None, theme: "Divine Knowledge" },
    DailyAyahRef { surah: 7, ayah: 156, end_ayah: None, theme: "All-Encompassing Mercy" },
    DailyAyahRef { surah: 9, ayah: 40, end_ayah: None, theme: "Tranquility & Trust" },
    DailyAyahRef { surah: 13, ayah: 11, end_ayah: None, theme: "Inner Renewal" },
    DailyAyahRef { surah: 13, ayah: 28, end_ayah: None, theme: "Peace of Heart" },
    DailyAyahRef { surah: 14, ayah: 7, end_ayah: None, theme: "Gratitude" },
    DailyAyahRef { surah: 16, ayah: 90, end_ayah: None, theme: "Justice & Kindness" },
    DailyAyahRef { surah: 16, ayah: 97, end_ayah: None, theme: "A Good Life" },
    DailyAyahRef { surah: 17, ayah: 23, end_ayah: Some(24), theme: "Honoring Parents" },
    DailyAyahRef { surah: 17, ayah: 82, end_ayah: None, theme: "Healing & Mercy" },
    DailyAyahRef { surah: 20, ayah: 25, end_ayah: Some(28), theme: "Clarity & Ease" },
    DailyAyahRef { surah: 21, ayah: 87, end_ayah: None, theme: "Turning Back in Prayer" },
    DailyAyahRef { surah: 24, ayah: 35, end_ayah: None, theme: "Verse of Light" },
    DailyAyahRef { surah: 25, ayah: 63, end_ayah: None, theme: "Humility & Peace" },
    DailyAyahRef { surah: 28, ayah: 77, end_ayah: None, theme: "Doing Good" },
    DailyAyahRef { surah: 29, ayah: 69, end_ayah: None, theme: "Striving & Guidance" },
    DailyAyahRef { surah: 31, ayah: 17, end_ayah: Some(18), theme: "Wisdom & Humility" },
    DailyAyahRef { surah: 39, ayah: 53, end_ayah: None, theme: "Hope in Mercy" },
    DailyAyahRef { surah: 41, ayah: 34, end_ayah: None, theme: "Repelling Evil with Good" },
    DailyAyahRef { surah: 49, ayah: 13, end_ayah: None, theme: "Human Brotherhood" },
    DailyAyahRef { surah: 55, ayah: 13, end_ayah: None, theme: "Favors & Gratitude" },
    DailyAyahRef { surah: 65, ayah: 2, end_ayah: Some(3), theme: "Reliance & Provision" },
    DailyAyahRef { surah: 93, ayah: 1, end_ayah: Some(5), theme: "Comfort & Promise" },
    DailyAyahRef { surah: 94, ayah: 5, end_ayah: Some(6), theme: "With Hardship Comes Ease" },
    DailyAyahRef { surah: 103, ayah: 1, end_ayah: Some(3), theme: "Time, Truth & Patience" },
    DailyAyahRef { surah: 112, ayah: 1, end_ayah: Some(4), theme: "Sincerity & Oneness" },
];

/// Deterministically pick a Daily Ayah for `(year, month, day)`.
pub fn pick_daily_ayah(year: i32, month: u32, day: u32) -> DailyAyahRef {
    let day_num = days_since_epoch(year, month, day).unwrap_or(0);
    let jan1 = days_since_epoch(year, 1, 1).unwrap_or(0);
    let day_of_year = (day_num - jan1).max(0) as usize;
    let mut order: Vec<(DailyAyahRef, u32)> = CURATED_DAILY_AYAHS
        .iter()
        .copied()
        .map(|a| {
            let h = hash_verse_of_the_day_key(&format!("quran|{year}|{}:{}", a.surah, a.ayah));
            (a, h)
        })
        .collect();
    order.sort_by_key(|&(_, h)| h);
    order[day_of_year % order.len()].0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_bible_references() {
        assert_eq!(
            parse_bible_reference("John 3:16"),
            Some(ParsedBibleRef {
                book_id: "JHN",
                book_name: "John",
                chapter: 3,
                verse: Some(16),
                end_verse: None,
            })
        );
        assert_eq!(
            parse_bible_reference("1 Cor 13:4-7"),
            Some(ParsedBibleRef {
                book_id: "1CO",
                book_name: "1 Corinthians",
                chapter: 13,
                verse: Some(4),
                end_verse: Some(7),
            })
        );
        assert_eq!(
            parse_bible_reference("Ps 23"),
            Some(ParsedBibleRef {
                book_id: "PSA",
                book_name: "Psalms",
                chapter: 23,
                verse: None,
                end_verse: None,
            })
        );
        assert_eq!(
            parse_bible_reference("Jude 24"),
            Some(ParsedBibleRef {
                book_id: "JUD",
                book_name: "Jude",
                chapter: 1,
                verse: Some(24),
                end_verse: None,
            })
        );
        assert_eq!(parse_bible_reference("hello world"), None);
    }

    #[test]
    fn parses_quran_references() {
        assert_eq!(
            parse_quran_reference("2:255"),
            Some(ParsedQuranRef {
                surah: 2,
                ayah: Some(255),
                end_ayah: None,
            })
        );
        assert_eq!(
            parse_quran_reference("Surah 94:5-6"),
            Some(ParsedQuranRef {
                surah: 94,
                ayah: Some(5),
                end_ayah: Some(6),
            })
        );
        assert_eq!(
            parse_quran_reference("36"),
            Some(ParsedQuranRef {
                surah: 36,
                ayah: None,
                end_ayah: None,
            })
        );
        assert_eq!(parse_quran_reference("115:1"), None);
    }

    #[test]
    fn daily_ayah_is_deterministic() {
        let a = pick_daily_ayah(2026, 12, 16);
        let b = pick_daily_ayah(2026, 12, 16);
        assert_eq!(a, b);
    }
}
