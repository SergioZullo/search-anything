//! What is wrong with the text read from a page, port of Swift's `PageTextProblem` (SearchText.swift:178-225).

use unicode_normalization::UnicodeNormalization;

/// Why a page's text layer can't be used as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTextProblem {
    /// Bengali or Hindi read in glyph order: vowel signs ahead of their consonants, conjuncts lost. The page is used as
    /// a picture instead.
    GlyphOrder,
    /// Arabic letters lost where the font drew a lam ligature: a bare alef (not U+0623: "أ.د." and "ذ.م.م" are real
    /// abbreviations) before a `?`, `.` or U+FFFD and then an Arabic letter, twice or more. The page is read again by OCR.
    LostLetters,
}

const ARABIC: std::ops::RangeInclusive<u32> = 0x0600..=0x06FF;

impl PageTextProblem {
    /// `None` when the text is fine. Glyph order is looked for first.
    pub fn check(text: &str) -> Option<PageTextProblem> {
        let (mut vowel_signs, mut misplaced, mut lost_letters) = (0usize, 0usize, 0usize);
        let (mut previous, mut before_previous) = (' ', ' ');
        for scalar in text.nfc() {
            let value = scalar as u32;
            if is_indic_vowel_sign(value) {
                vowel_signs += 1;
                if !is_indic_consonant_or_nukta(previous as u32) {
                    misplaced += 1;
                }
            }
            if before_previous == '\u{0627}'
                && matches!(previous, '?' | '.' | '\u{FFFD}')
                && ARABIC.contains(&value)
                && scalar.is_alphabetic()
            {
                lost_letters += 1;
            }
            before_previous = previous;
            previous = scalar;
        }
        if vowel_signs >= 10 && misplaced * 20 >= vowel_signs {
            return Some(PageTextProblem::GlyphOrder);
        }
        if lost_letters >= 2 {
            return Some(PageTextProblem::LostLetters);
        }
        None
    }
}

/// Dependent vowel signs of Bengali and Devanagari: in a real word each follows a consonant (or its nukta).
fn is_indic_vowel_sign(value: u32) -> bool {
    matches!(value,
        0x09BE..=0x09C4 | 0x09C7 | 0x09C8 | 0x09CB | 0x09CC | 0x09D7 | 0x09E2 | 0x09E3
        | 0x093A | 0x093B | 0x093E..=0x094C | 0x094E | 0x094F | 0x0955..=0x0957 | 0x0962 | 0x0963)
}

fn is_indic_consonant_or_nukta(value: u32) -> bool {
    matches!(value,
        0x0995..=0x09B9 | 0x09BC | 0x09CE | 0x09DC | 0x09DD | 0x09DF | 0x09F0 | 0x09F1
        | 0x0915..=0x0939 | 0x093C | 0x0958..=0x095F | 0x0979..=0x097F)
}

/// True when the text has an Arabic-block scalar (`Script.arabic.contains`).
pub(crate) fn has_arabic(text: &str) -> bool {
    text.chars().any(|c| ARABIC.contains(&(c as u32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The strings of SearchTextTests.swift `garbledPageTextIsNoticed`, as PDFKit reads Bengali and Arabic pages.
    const GLYPH_ORDER: &str =
        "বািড় ভাড়ার চিপ ধানমি ৭ নর রােডর িতন বডরেমর াট মািসক ২৫,০০০ টাকা ভাড়ায় দওয়া হেলা। ভাড়ায়া দুই মােসর";
    const BENGALI: &str =
        "বাড়ি ভাড়ার চুক্তিপত্র। ধানমন্ডি ৭ নম্বর রোডের তিন বেডরুমের ফ্ল্যাটটি মাসিক ২৫,০০০ টাকা ভাড়ায় দেওয়া হলো।";
    const LOST: &str = "ارتفعت ا.بيعات بنسبة خمسة عشر با.ئة في الربع الثالث. زرنا مدينة البتراء ا?ثرية في جنوب ا?ردن.";
    const ARABIC_OK: &str = "ارتفعت المبيعات بنسبة خمسة عشر بالمئة في الربع الثالث. زرنا مدينة البتراء الأثرية في جنوب الأردن.";

    #[test]
    fn glyph_order_bengali_is_noticed() {
        assert_eq!(
            PageTextProblem::check(GLYPH_ORDER),
            Some(PageTextProblem::GlyphOrder)
        );
    }

    #[test]
    fn real_bengali_is_fine() {
        assert_eq!(PageTextProblem::check(BENGALI), None);
    }

    #[test]
    fn arabic_with_lost_letters_is_noticed() {
        assert_eq!(
            PageTextProblem::check(LOST),
            Some(PageTextProblem::LostLetters)
        );
    }

    #[test]
    fn real_arabic_is_fine() {
        assert_eq!(PageTextProblem::check(ARABIC_OK), None);
    }

    #[test]
    fn english_with_question_marks_and_dots_is_fine() {
        assert_eq!(
            PageTextProblem::check("Revenue grew 20%. See p.4?No. Done."),
            None
        );
    }

    // SearchTextTests.swift `realArabicAbbreviationsAreNotLostLetters`.
    #[test]
    fn real_arabic_abbreviations_are_not_lost_letters() {
        let text = "أ.د.محمد علي، أستاذ في الجامعة. د.خالد و د.سارة من شركة ذ.م.م للتجارة";
        assert_eq!(PageTextProblem::check(text), None);
    }

    #[test]
    fn private_use_bullets_are_fine() {
        let bullets = "\u{F0B7} Item one of the slide\n".repeat(6);
        assert_eq!(PageTextProblem::check(&bullets), None);
    }

    #[test]
    fn glyph_order_wins_over_lost_letters() {
        let both = format!("{GLYPH_ORDER} {LOST}");
        assert_eq!(
            PageTextProblem::check(&both),
            Some(PageTextProblem::GlyphOrder)
        );
    }

    #[test]
    fn fewer_than_ten_vowel_signs_are_never_glyph_order() {
        assert_eq!(PageTextProblem::check("\u{09BE}\u{09BE}\u{09BE}"), None);
    }

    #[test]
    fn one_lost_letter_is_not_enough() {
        assert_eq!(PageTextProblem::check("ارتفعت ا.بيعات بنسبة"), None);
    }

    #[test]
    fn decomposed_bengali_vowel_signs_are_composed_before_they_are_counted() {
        // E (U+09C7) then AA (U+09BE) after a consonant is the one letter O (U+09CB) once composed: fine. Uncomposed,
        // the AA follows a vowel sign and every one would count as misplaced.
        let text = "\u{0995}\u{09C7}\u{09BE} ".repeat(12);
        assert_eq!(PageTextProblem::check(&text), None);
    }
}
