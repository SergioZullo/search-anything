//! Text the way keyword search keeps it and matches it: `SearchText.swift` of the Swift engine, with `Landmark` and
//! `PageTextProblem`.
//!
//! Swift notions reproduced (see `swift`): `precomposedStringWithCompatibilityMapping` is NFKC;
//! `CharacterSet.letters`, `.whitespacesAndNewlines` and `.alphanumerics` are by scalar and have their own members;
//! `split(whereSeparator: \.isWhitespace)` goes by character; a `String.Index` moves by character, so a match is
//! widened to whole characters; `\s+` in `replacingOccurrences(options: .regularExpression)` is ICU's
//! `[\t\n\f\r\p{Z}]`; `NSString.range(of:)` counts UTF-16 units, here scalars (`swift::search`).

use crate::swift::{self, search};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// NFKC (Arabic presentation forms and ligatures become plain letters, full-width becomes ASCII, and Bengali's two
/// spellings of "ো" become one), invisible formatting characters dropped (Bengali's zero-width joiners, direction
/// marks), and Arabic the way people type it: no tatweel, no short-vowel marks, one alef.
pub fn normalized(text: &str) -> String {
    let compatible = swift::nfkc(text);
    let mut out = String::with_capacity(compatible.len());
    for c in compatible.chars() {
        match c as u32 {
            0x200B => out.push(' '), // zero-width space: a word break (Thai, Khmer)
            // joiners, direction marks, soft hyphen, BOM
            0x00AD
            | 0x061C
            | 0x200C..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x2069
            | 0xFEFF => {}
            // tatweel; harakat and the dagger alef
            0x0640 | 0x064B..=0x065F | 0x0670 => {}
            // alef with hamza or madda, wasla → alef
            0x0622 | 0x0623 | 0x0625 | 0x0671 => out.push('\u{0627}'),
            _ => out.push(c),
        }
    }
    out
}

const INDIC: std::ops::RangeInclusive<u32> = 0x0900..=0x0DFF;
const ARABIC: std::ops::RangeInclusive<u32> = 0x0600..=0x06FF;

/// True for words of scripts that attach endings to words (Bengali, Hindi, Arabic): keyword search matches them as
/// prefixes, so "কুমির" finds "কুমিরও" and "مدرس" finds "مدرسة".
pub fn inflects(word: &str) -> bool {
    word.chars()
        .any(|c| INDIC.contains(&(c as u32)) || ARABIC.contains(&(c as u32)))
}

/// Whether text says something in words: at least a fifth of what isn't space is letters (marks count, such as Bengali
/// vowel signs). A data dump or a table of numbers isn't, and gets keyword search only.
pub fn has_words(text: &str) -> bool {
    let (mut letters, mut others) = (0usize, 0usize);
    for c in text
        .chars()
        .filter(|&c| !swift::in_whitespaces_and_newlines(c))
    {
        if swift::in_letters(c) {
            letters += 1;
        } else {
            others += 1;
        }
    }
    letters > 0 && letters * 4 >= others
}

/// Enough prose for a vector: `has_words`, and at least four words with a letter in them. A stub (`DEBUG=true`,
/// `root = true`, a two-line .gitignore) passes the letters test and then wins generic queries on meaning alone.
pub fn has_prose(text: &str) -> bool {
    if !has_words(text) {
        return false;
    }
    swift::split_whitespace_characters(text)
        .iter()
        .filter(|w| w.chars().any(swift::in_letters))
        .take(4)
        .count()
        >= 4
}

fn is_word_character(g: &str) -> bool {
    g.chars().any(swift::in_alphanumerics)
}

/// Where `word` is in `text` as keyword search would find it (normalized, ignoring case and accents), as byte ranges of
/// the text as it's written: whole words, and for a word of a language that attaches endings, the whole word it starts
/// ("কুমির" marks all of "কুমিরের"). For marking matches on what's shown (it never splits a letter from its vowel sign).
pub fn matches(word: &str, text: &str) -> Vec<(usize, usize)> {
    let needle = swift::lowercased(&normalized(word));
    if needle.is_empty() {
        return Vec::new();
    }
    // The text normalized one character at a time, remembering which character each scalar came from.
    let chars: Vec<(usize, &str)> = text.grapheme_indices(true).collect();
    let mut folded: Vec<char> = Vec::with_capacity(text.len());
    let mut origin: Vec<usize> = Vec::with_capacity(text.len());
    for (index, (_, g)) in chars.iter().enumerate() {
        for c in swift::lowercased(&normalized(g)).chars() {
            folded.push(c);
            origin.push(index);
        }
    }
    let byte_at = |index: usize| chars.get(index).map_or(text.len(), |c| c.0);
    let prefix = inflects(word);
    let mut found: Vec<(usize, usize)> = Vec::new(); // in characters
    let mut from = 0;
    while found.len() < 500 {
        let Some((start, end)) = search::ns_range_of(&folded, &needle, from) else {
            break;
        };
        from = end;
        if end <= start || end > origin.len() {
            continue;
        }
        let (lower, mut upper) = (origin[start], origin[end - 1] + 1);
        if lower > 0 && is_word_character(chars[lower - 1].1) {
            continue;
        }
        if upper < chars.len() && is_word_character(chars[upper].1) {
            if !prefix {
                continue;
            }
            while upper < chars.len() && is_word_character(chars[upper].1) {
                upper += 1;
            }
        }
        if found.last().is_some_and(|&(a, b)| a < upper && lower < b) {
            continue;
        }
        found.push((lower, upper));
    }
    found
        .into_iter()
        .map(|(a, b)| (byte_at(a), byte_at(b)))
        .collect()
}

/// One line from `text` around the first of `terms` it has, the terms marked « » as SQLite's snippet() marks them: the
/// excerpt of a keyword match, from the text as it's written. `None` when none of the terms is in it.
pub fn snippet(text: &str, terms: &[String], words: usize) -> Option<String> {
    let mut marks: Vec<(usize, usize)> = terms.iter().flat_map(|t| matches(t, text)).collect();
    marks.sort_by_key(|m| m.0); // stable, as Swift's sort is in practice
    let &(first_lower, first_upper) = marks.first()?;
    let chars: Vec<(usize, &str)> = text.grapheme_indices(true).collect();
    let index_of = |byte: usize| chars.partition_point(|c| c.0 < byte);
    let (first_lower_i, first_upper_i) = (index_of(first_lower), index_of(first_upper));
    // About `words` words, starting a few before the first match.
    let mut start = first_lower_i;
    let mut before = 0;
    while start > 0 && before < words / 3 {
        start -= 1;
        if swift::is_whitespace(chars[start].1)
            && start < first_lower_i
            && !swift::is_whitespace(chars[start + 1].1)
        {
            before += 1;
        }
    }
    if start > 0 || chars.get(start).is_some_and(|c| swift::is_whitespace(c.1)) {
        start += 1;
    }
    let mut end = first_upper_i;
    let mut after = 0;
    while end < chars.len() && after < words.saturating_sub(before) {
        if swift::is_whitespace(chars[end].1) {
            after += 1;
        }
        end += 1;
    }
    let byte = |i: usize| chars.get(i).map_or(text.len(), |c| c.0);
    let (start_b, end_b) = (byte(start), byte(end));
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    let mut cursor = start_b;
    for &(lower, upper) in &marks {
        if lower >= start_b && upper <= end_b && lower >= cursor {
            out.push_str(&text[cursor..lower]);
            out.push('«');
            out.push_str(&text[lower..upper]);
            out.push('»');
            cursor = upper;
        }
    }
    out.push_str(&text[cursor.min(end_b)..end_b]);
    if end < chars.len() {
        out.push('…');
    }
    Some(swift::trim_whitespaces(&collapse_spaces(&out)).to_owned())
}

/// `\s+` → " " (as measured, `\s` is U+0009 to U+000D, U+0085 and `\p{Z}`).
fn collapse_spaces(text: &str) -> String {
    let is_space = |c: char| matches!(c, '\t'..='\r' | '\u{85}') || is_separator(c);
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if is_space(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// Unicode general category Z (separators: Zs, Zl, Zp).
fn is_separator(c: char) -> bool {
    matches!(
        c as u32,
        0x20 | 0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000
    )
}

/// What's wrong with the text PDFKit read from a page, when the page's text layer can't be used as it is
/// (`PageTextProblem`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTextProblem {
    /// Bengali or Hindi read in glyph order: vowel signs ahead of their consonants, conjuncts lost.
    GlyphOrder,
    /// Arabic letters lost where the font drew a lam ligature: a bare alef before a "?" or ".".
    LostLetters,
}

impl PageTextProblem {
    /// `PageTextProblem.check`.
    pub fn check(text: &str) -> Option<Self> {
        let text: String = text.nfc().collect();
        let (mut vowel_signs, mut misplaced, mut lost_letters) = (0usize, 0usize, 0usize);
        let (mut previous, mut before_previous) = (' ', ' ');
        for scalar in text.chars() {
            if is_indic_vowel_sign(scalar as u32) {
                vowel_signs += 1;
                if !is_indic_consonant_or_nukta(previous as u32) {
                    misplaced += 1;
                }
            }
            if before_previous == '\u{0627}'
                && matches!(previous, '?' | '.' | '\u{FFFD}')
                && ARABIC.contains(&(scalar as u32))
                && swift::is_letter(scalar.encode_utf8(&mut [0; 4]))
            {
                lost_letters += 1;
            }
            before_previous = previous;
            previous = scalar;
        }
        if vowel_signs >= 10 && misplaced * 20 >= vowel_signs {
            return Some(Self::GlyphOrder);
        }
        if lost_letters >= 2 {
            return Some(Self::LostLetters);
        }
        None
    }
}

/// Dependent vowel signs of Bengali and Devanagari: in a real word, each follows a consonant (or its nukta).
fn is_indic_vowel_sign(v: u32) -> bool {
    matches!(v,
        0x09BE..=0x09C4 | 0x09C7 | 0x09C8 | 0x09CB | 0x09CC | 0x09D7 | 0x09E2 | 0x09E3
        | 0x093A | 0x093B | 0x093E..=0x094C | 0x094E | 0x094F | 0x0955..=0x0957 | 0x0962 | 0x0963)
}

fn is_indic_consonant_or_nukta(v: u32) -> bool {
    matches!(v,
        0x0995..=0x09B9 | 0x09BC | 0x09CE | 0x09DC | 0x09DD | 0x09DF | 0x09F0 | 0x09F1
        | 0x0915..=0x0939 | 0x093C | 0x0958..=0x095F | 0x0979..=0x097F)
}

/// Words to search for in a PDF so its page is among the matches: the first of `words` that's on that page, spelled as
/// the page spells it, preferring one that isn't on an earlier page (`Landmark.find`). `None` for page 1 (it opens
/// there anyway), or when none of the words is on it. `texts` are the PDF's pages 1 through `page`.
pub fn landmark_find(page: usize, texts: &[String], words: &[String]) -> Option<String> {
    if page <= 1 || texts.len() < page {
        return None;
    }
    let target = &texts[page - 1];
    let before: Vec<String> = texts[..page - 1]
        .iter()
        .map(|t| swift::lowercased(&normalized(t)))
        .collect();
    let on_page: Vec<&str> = words
        .iter()
        .filter(|w| swift::count(w) >= 3)
        .filter_map(|word| matches(word, target).first().map(|&(a, b)| &target[a..b]))
        .collect();
    on_page
        .iter()
        .find(|word| {
            let needle = swift::lowercased(&normalized(word));
            !before.iter().any(|b| swift::contains(b, &needle))
        })
        .or(on_page.first())
        .map(|w| (*w).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_have_words_but_no_prose() {
        for stub in [
            "DEBUG=true",
            "root = true",
            "#separator:pipe",
            "id,name,value",
            "User-agent: *",
            "# Ignore logs\n*.log",
        ] {
            assert!(has_words(stub), "{stub}");
            assert!(!has_prose(stub), "{stub}");
        }
        assert!(has_prose("Buy milk, eggs and bread tomorrow"));
        assert!(!has_prose("Meeting at 3"));
        assert!(!has_prose("12 34 56 78 90"));
    }

    #[test]
    fn normalized_folds_what_is_typed_differently() {
        assert_eq!(normalized("الْمَكْتَبَةَ"), "المكتبة"); // harakat
        assert_eq!(normalized("إلى الأردن"), "الى الاردن"); // alef forms
        assert_eq!(normalized("مـــرحبا"), "مرحبا"); // tatweel
        assert_eq!(normalized("\u{FEFB}"), "\u{0644}\u{0627}"); // the lam-alef ligature
        assert_eq!(normalized("\u{FB01}le"), "file");
        assert_eq!(normalized("র\u{200D}্যাব"), "র্যাব"); // zero-width joiner
        assert_eq!(normalized("\u{09C7}\u{09BE}"), "\u{09CB}");
        assert_eq!(normalized("a\u{200B}b"), "a b");
    }

    #[test]
    fn languages_with_endings_inflect() {
        assert!(inflects("কুমির"));
        assert!(inflects("مدرسة"));
        assert!(!inflects("payment"));
    }

    #[test]
    fn garbled_page_text_is_noticed() {
        let glyph_order =
            "বািড় ভাড়ার চিপ ধানমি ৭ নর রােডর িতন বডরেমর াট মািসক ২৫,০০০ টাকা ভাড়ায় দওয়া হেলা। ভাড়ায়া দুই মােসর";
        let bengali =
            "বাড়ি ভাড়ার চুক্তিপত্র। ধানমন্ডি ৭ নম্বর রোডের তিন বেডরুমের ফ্ল্যাটটি মাসিক ২৫,০০০ টাকা ভাড়ায় দেওয়া হলো।";
        let lost = "ارتفعت ا.بيعات بنسبة خمسة عشر با.ئة في الربع الثالث. زرنا مدينة البتراء ا?ثرية في جنوب ا?ردن.";
        let arabic = "ارتفعت المبيعات بنسبة خمسة عشر بالمئة في الربع الثالث. زرنا مدينة البتراء الأثرية في جنوب الأردن.";
        assert_eq!(
            PageTextProblem::check(glyph_order),
            Some(PageTextProblem::GlyphOrder)
        );
        assert_eq!(PageTextProblem::check(bengali), None);
        assert_eq!(
            PageTextProblem::check(lost),
            Some(PageTextProblem::LostLetters)
        );
        assert_eq!(PageTextProblem::check(arabic), None);
        assert_eq!(
            PageTextProblem::check("Revenue grew 20%. See p.4?No. Done."),
            None
        );
    }

    #[test]
    fn real_arabic_abbreviations_are_not_lost_letters() {
        assert_eq!(
            PageTextProblem::check(
                "أ.د.محمد علي، أستاذ في الجامعة. د.خالد و د.سارة من شركة ذ.م.م للتجارة"
            ),
            None
        );
        let bullets = "\u{F0B7} Item one of the slide\n".repeat(6);
        assert_eq!(PageTextProblem::check(&bullets), None);
    }

    fn found(word: &str, text: &str) -> Vec<String> {
        matches(word, text)
            .into_iter()
            .map(|(a, b)| text[a..b].to_owned())
            .collect()
    }

    #[test]
    fn matches_are_found_as_keyword_search_finds_them_but_shown_as_written() {
        assert_eq!(
            found("الاردن", "زرنا مدينة البتراء الأثرية في جنوب الأردن."),
            ["الأردن"]
        );
        assert_eq!(found("المكتبة", "إِنَّ الْمَكْتَبَةَ تُغْلَقُ"), ["الْمَكْتَبَةَ"]);
        assert_eq!(found("কুমির", "একটি বড় কুমিরের ছবি"), ["কুমিরের"]);
        assert_eq!(found("day", "Sunday trip: day two"), ["day"]);
        let turkish = format!("{} son kelime", "İ".repeat(60));
        assert_eq!(found("kelime", &turkish), ["kelime"]);
    }

    #[test]
    fn snippets_fold_next_line_and_vertical_tab_like_any_space() {
        let spaced = snippet("x\u{85}nel\u{0B}here", &["nel".to_owned()], 12);
        assert_eq!(spaced.as_deref(), Some("x «nel» here"));
    }

    #[test]
    fn a_conjunct_is_not_matched_by_its_last_letter_in_short_text_only() {
        assert_eq!(found("ষ", "ক্ষ"), Vec::<String>::new());
        let long = format!("ক্ষ{}", "x".repeat(100));
        assert_eq!(found("ষ", &long), vec![long]);
    }

    #[test]
    fn snippets_quote_the_text_as_written() {
        let text = "قَالَ مُحَمَّدٌ إِنَّ الْمَكْتَبَةَ الْعَامَّةَ تُغْلَقُ فِي السَّاعَةِ الثَّامِنَةِ مَسَاءً يَوْمَ الْخَمِيسِ";
        let snippet = snippet(text, &["المكتبة".to_owned()], 12);
        assert!(snippet.is_some_and(|s| s.contains("«الْمَكْتَبَةَ»")));
        assert_eq!(super::snippet(text, &["كلمة".to_owned()], 12), None);
    }

    #[test]
    fn landmark_finds_the_page_in_preview() {
        let pages: Vec<String> = [
            "Quarterly business review\nRevenue grew in Japan and Europe.",
            "Hiking trip to Mount Fuji\nWe took the Yoshida trail from the fifth station in Japan.",
        ]
        .map(String::from)
        .to_vec();
        let w = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            landmark_find(2, &pages, &w(&["japan", "Yoshida"])),
            Some("Yoshida".into())
        );
        assert_eq!(
            landmark_find(2, &pages, &w(&["japan", "bread"])),
            Some("Japan".into())
        );
        assert_eq!(landmark_find(2, &pages, &w(&["bread"])), None);
        assert_eq!(landmark_find(1, &pages, &w(&["japan"])), None);
        let arabic: Vec<String> = [
            "التقرير الربعي",
            "رحلة إلى البتراء\nزرنا مدينة البتراء الأثرية في جنوب الأردن",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            landmark_find(2, &arabic, &w(&["الاردن"])),
            Some("الأردن".into())
        );
        let garbled: Vec<String> = ["التقرير الربعي", "زرنا مدينة البتراء ا?ثرية في جنوب ا?ردن"]
            .map(String::from)
            .to_vec();
        assert_eq!(landmark_find(2, &garbled, &w(&["الاردن"])), None);
    }
}
