//! What the Swift engine does with a query before it touches the index: `Searcher`'s pure static parts, `Prompts` and
//! `CodeQuery` (Model.swift).
//!
//! Swift notions reproduced (see `swift`): `Set<String>` and `Dictionary<String, _>` compare by canonical equivalence;
//! `components(separatedBy: CharacterSet.alphanumerics.inverted)` is by scalar; `unicodeScalars.count`, `count` and
//! `prefix(_:)` are different lengths; `Character.isNumber`, `.isLetter` go by first scalar.

use crate::kinds::FileKind;
use crate::swift;
use crate::text;
use std::collections::HashSet;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

/// (The Windows and Linux app's previews keep the same list in shell/ui/results.js.)
const STOPWORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "of",
    "in",
    "on",
    "at",
    "to",
    "for",
    "with",
    "and",
    "or",
    "my",
    "me",
    "that",
    "this",
    "these",
    "those",
    "from",
    "about",
    "where",
    "what",
    "which",
    "who",
    "when",
    "is",
    "was",
    "are",
    "were",
    "be",
    "it",
    "its",
    "some",
    "any",
    "find",
    "show",
    "file",
    "files",
    "photo",
    "photos",
    "picture",
    "image",
    "images",
    "screenshot",
    "screenshots",
    "video",
    "videos",
    "pdf",
    "document",
    "documents",
    "recording",
    // Bengali and Arabic (normalized, as `terms` sees them)
    "এবং",
    "ও",
    "এই",
    "সেই",
    "একটি",
    "আমার",
    "থেকে",
    "জন্য",
    "সাথে",
    "মধ্যে",
    "কোথায়",
    "কোন",
    "কী",
    "কি",
    "যে",
    "ছবি",
    "স্ক্রিনশট",
    "ভিডিও",
    "ফাইল",
    "পিডিএফ",
    "في",
    "من",
    "على",
    "الى",
    "عن",
    "مع",
    "هذا",
    "هذه",
    "ذلك",
    "التي",
    "الذي",
    "اين",
    "ما",
    "صورة",
    "صور",
    "لقطة",
    "شاشة",
    "فيديو",
    "ملف",
    "مستند",
];

/// The kind words of a query and the kind each asks for (`Searcher.kindWords`).
const KIND_WORDS: &[(&str, FileKind)] = &[
    ("screenshot", FileKind::Screenshot),
    ("screenshots", FileKind::Screenshot),
    ("photo", FileKind::Image),
    ("photos", FileKind::Image),
    ("picture", FileKind::Image),
    ("pictures", FileKind::Image),
    ("image", FileKind::Image),
    ("images", FileKind::Image),
    ("pdf", FileKind::Pdf),
    ("pdfs", FileKind::Pdf),
    ("paper", FileKind::Pdf),
    ("papers", FileKind::Pdf),
    ("document", FileKind::Doc),
    ("documents", FileKind::Doc),
    ("note", FileKind::Doc),
    ("notes", FileKind::Doc),
    ("video", FileKind::Video),
    ("videos", FileKind::Video),
    ("clip", FileKind::Video),
    ("movie", FileKind::Video),
    ("audio", FileKind::Audio),
    ("song", FileKind::Audio),
    ("podcast", FileKind::Audio),
    ("voice", FileKind::Audio),
    ("sound", FileKind::Audio),
    ("স্ক্রিনশট", FileKind::Screenshot),
    ("ছবি", FileKind::Image),
    ("পিডিএফ", FileKind::Pdf),
    ("নোট", FileKind::Doc),
    ("ভিডিও", FileKind::Video),
    ("অডিও", FileKind::Audio),
    ("গান", FileKind::Audio),
    ("রেকর্ডিং", FileKind::Audio),
    ("لقطة", FileKind::Screenshot),
    ("صورة", FileKind::Image),
    ("صور", FileKind::Image),
    ("مستند", FileKind::Doc),
    ("ملاحظات", FileKind::Doc),
    ("فيديو", FileKind::Video),
    ("مقطع", FileKind::Video),
    ("صوت", FileKind::Audio),
    ("تسجيل", FileKind::Audio),
    ("اغنية", FileKind::Audio),
];

/// A string as a `Set<String>` member sees it: decomposed, so canonically equal strings are equal.
fn set_key(s: &str) -> String {
    if s.is_ascii() {
        s.to_owned()
    } else {
        s.nfd().collect()
    }
}

fn stopword_keys() -> &'static HashSet<String> {
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| STOPWORDS.iter().map(|w| set_key(w)).collect())
}

/// The content words of a query, normalized as keyword search keeps its text (`text::normalized`). Kind words
/// ("screenshot", "video") and stopwords are dropped: they describe what to look for, not what's in it. Words of two
/// letters or more count; a Bengali letter with its vowel sign ("মা") is two.
pub fn terms(query: &str) -> Vec<String> {
    let lowered = swift::lowercased(&text::normalized(query));
    let mut seen: HashSet<String> = HashSet::new();
    swift::split_non_alphanumerics(&lowered)
        .into_iter()
        .filter(|w| {
            w.chars().count() >= 2
                && !stopword_keys().contains(&set_key(w))
                && seen.insert(set_key(w))
        })
        .map(str::to_owned)
        .collect()
}

/// FTS5 patterns for the query's words: quoted, and as prefixes for the last word while it's being typed and for words
/// of languages that attach endings (`text::inflects`). `search` makes a word that's in no file a prefix too (that
/// part needs the index and isn't here).
pub fn patterns(terms: &[String], prefix_last: bool) -> Vec<String> {
    terms
        .iter()
        .enumerate()
        .map(|(index, term)| {
            let prefix = (prefix_last && index + 1 == terms.len()) || text::inflects(term);
            format!("\"{term}\"{}", if prefix { "*" } else { "" })
        })
        .collect()
}

/// The query's words as an FTS5 OR-query.
pub fn fts_query(query: &str, prefix_last: bool) -> Option<String> {
    let words = terms(query);
    if words.is_empty() {
        return None;
    }
    Some(patterns(&words, prefix_last).join(" OR "))
}

/// Codes and IDs ("K7Q2LM", "TRX50") and long numbers ("4815162342": an order, a phone number) mean nothing to an
/// embedding but everything to keyword search: a query made of them weighs words double and meaning half.
pub fn is_lookup(terms: &[String]) -> bool {
    !terms.is_empty()
        && terms.iter().all(|t| {
            swift::graphemes(t).any(swift::is_number)
                && (swift::graphemes(t).any(swift::is_letter) || swift::count(t) >= 4)
        })
}

/// Kinds the query asks for ("…in a video", "screenshot of…", "ভিডিওতে"): a soft boost, not a filter. Bengali attaches
/// case endings, so a Bengali kind word also counts at the start of a longer word. The result is in the order the kinds
/// are first asked for, each once.
pub fn kind_hints(query: &str) -> Vec<FileKind> {
    let lowered = swift::lowercased(&text::normalized(query));
    let mut hints: Vec<FileKind> = Vec::new();
    for word in swift::split_non_alphanumerics(&lowered) {
        let exact = KIND_WORDS
            .iter()
            .find(|(key, _)| swift::canonical_eq(key, word));
        let found = exact.or_else(|| {
            KIND_WORDS.iter().find(|(key, _)| {
                text::inflects(key) && key.chars().count() >= 3 && swift::has_prefix(word, key)
            })
        });
        if let Some(&(_, kind)) = found
            && !hints.contains(&kind)
        {
            hints.push(kind);
        }
    }
    hints
}

/// What produced a segment's vector (`Modality`). Scores are normalized per modality because text vectors score higher
/// than image or audio vectors for the same topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Modality {
    /// No vector.
    None,
    /// Text.
    Text,
    /// A picture.
    Image,
    /// Sound.
    Audio,
}

impl Modality {
    /// Every modality, in the order the Swift enum lists them (`CaseIterable`).
    pub const ALL: [Modality; 4] = [
        Modality::None,
        Modality::Text,
        Modality::Image,
        Modality::Audio,
    ];

    fn index(self) -> usize {
        self as usize
    }
}

/// The average score of each modality for this query, in `Modality::ALL` order. Small groups (< 20 vectors) take the
/// average of all. `sets_scale` is false for the rows that are scored but don't set the scale.
pub fn modality_means(
    scores: &[f32],
    modality: &[Modality],
    sets_scale: Option<&[bool]>,
) -> [f64; 4] {
    let mut sum = [0.0f64; 4];
    let mut count = [0usize; 4];
    for row in 0..scores.len() {
        if sets_scale.is_none_or(|s| s[row]) {
            sum[modality[row].index()] += f64::from(scores[row]);
            count[modality[row].index()] += 1;
        }
    }
    // The original adds the sums of the modalities that have rows in the order its dictionary keeps them, which is not
    // the same from one run to the next; here it is the order of `Modality::ALL`.
    let all = (0..4)
        .filter(|&m| count[m] > 0)
        .map(|m| sum[m])
        .fold(0.0, |a, b| a + b)
        / count.iter().sum::<usize>().max(1) as f64;
    let mut out = [0.0; 4];
    for m in 0..4 {
        out[m] = if count[m] >= 20 {
            sum[m] / count[m] as f64
        } else {
            all
        };
    }
    out
}

/// This query's meaning scores: each vector's cosine similarity minus the average of its modality, in standard
/// deviations of all of them together. The scale (the averages and the deviation) comes from the vectors in
/// `sets_scale` (all by default).
pub fn meaning(scores: &[f32], modality: &[Modality], sets_scale: Option<&[bool]>) -> Vec<f64> {
    let means = modality_means(scores, modality, sets_scale);
    let centered: Vec<f64> = scores
        .iter()
        .zip(modality)
        .map(|(&s, m)| f64::from(s) - means[m.index()])
        .collect();
    let (mut count, mut sum) = (0.0f64, 0.0f64);
    for row in 0..centered.len() {
        if sets_scale.is_none_or(|s| s[row]) {
            count += 1.0;
            sum += centered[row];
        }
    }
    let mean = sum / count.max(1.0);
    let mut squares = 0.0f64;
    for row in 0..centered.len() {
        if sets_scale.is_none_or(|s| s[row]) {
            squares += (centered[row] - mean) * (centered[row] - mean);
        }
    }
    let deviation = (squares / count.max(1.0)).sqrt().max(0.02);
    centered.iter().map(|c| (c - mean) / deviation).collect()
}

/// How many of `scores` (best first) are strong: scoring at least `ratio` × the top one. The rest pass the gates but
/// trail far behind. Swift's `strongCount(hits, ratio: 0.5)` over the hits' scores.
pub fn strong_count(scores: &[f64], ratio: f64) -> usize {
    match scores.first() {
        Some(&top) if top > 0.0 => scores.iter().take_while(|&&s| s >= top * ratio).count(),
        _ => scores.len(),
    }
}

/// `strong_count` with the ratio the app uses.
pub const STRONG_RATIO: f64 = 0.5;

/// EmbeddingGemma 2's task prompts (model card). Media inputs take no prompt.
pub mod prompts {
    /// The prompt of a search.
    pub fn query(text: &str) -> String {
        format!("task: search result | query: {text}")
    }

    /// A search of the code index (`CodeQuery`): the model card's prompt for finding code by what it does.
    pub fn code_query(text: &str) -> String {
        format!("task: code retrieval | query: {text}")
    }

    /// A document, with its title (the path in its repo for code); no title is "none".
    pub fn document(title: Option<&str>, text: &str) -> String {
        let title = match title {
            Some(t) if !t.is_empty() => t,
            _ => "none",
        };
        format!("title: {title} | text: {text}")
    }
}

/// "code: retry with backoff": a search of the code index, and nothing else.
pub mod code_query {
    use crate::swift;

    /// What a query starts with to be one.
    pub const PREFIX: &str = "code:";

    /// What's typed after "code:" ("" for "code:" alone), or `None` for a search that isn't one of code.
    pub fn text_of(query: &str) -> Option<String> {
        let mut rest = query;
        while let Some(g) = swift::graphemes(rest).next() {
            if !swift::is_whitespace(g) {
                break;
            }
            rest = &rest[g.len()..];
        }
        if swift::count(rest) < PREFIX.chars().count() {
            return None;
        }
        let head = swift::prefix(rest, PREFIX.chars().count());
        if !swift::canonical_eq(&swift::lowercased(head), PREFIX) {
            return None;
        }
        Some(swift::trim_whitespaces_and_newlines(&rest[head.len()..]).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_words_of_languages_with_endings_are_prefixes() {
        assert_eq!(fts_query("কুমির", false).as_deref(), Some("\"কুমির\"*"));
        assert_eq!(
            fts_query("مدرسة الأطفال", false).as_deref(),
            Some("\"مدرسة\"* OR \"الاطفال\"*")
        );
        assert_eq!(fts_query("মা", false).as_deref(), Some("\"মা\"*"));
        assert_eq!(
            fts_query("payment error", false).as_deref(),
            Some("\"payment\" OR \"error\"")
        );
        assert_eq!(kind_hints("জেব্রার ভিডিওতে"), [FileKind::Video]);
        assert_eq!(kind_hints("صورة حمار وحشي"), [FileKind::Image]);
    }

    #[test]
    fn fts_query_drops_stopwords_and_kind_words() {
        assert_eq!(
            fts_query("the screenshot of my payment error", false).as_deref(),
            Some("\"payment\" OR \"error\"")
        );
        assert_eq!(fts_query("zebr", true).as_deref(), Some("\"zebr\"*"));
        assert_eq!(fts_query("a screenshot", false), None);
    }

    #[test]
    fn terms_are_unique_and_canonical() {
        assert_eq!(terms("Café cafe\u{301} CAFÉ"), ["café"]);
        assert_eq!(terms("x y zz"), ["zz"]);
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn codes_and_long_numbers_are_lookups() {
        assert!(is_lookup(&strings(&["k7q2lm"])));
        assert!(is_lookup(&strings(&["trx50"])));
        assert!(is_lookup(&strings(&["4815162342"])));
        assert!(is_lookup(&strings(&["2041"])));
        assert!(!is_lookup(&strings(&["417"]))); // too short to be an ID
        assert!(!is_lookup(&strings(&["inv", "2041"]))); // a word in it
        assert!(!is_lookup(&[]));
    }

    #[test]
    fn weaker_matches_fold_below_half_the_top_score() {
        assert_eq!(strong_count(&[6.0, 4.1, 3.0, 2.9, 0.7], STRONG_RATIO), 3);
        assert_eq!(strong_count(&[0.71], STRONG_RATIO), 1);
        assert_eq!(strong_count(&[], STRONG_RATIO), 0);
    }

    #[test]
    fn meaning_takes_out_each_modalitys_level_on_one_scale() {
        // Text scores sit higher than image scores here: that level comes out. The spread is shared.
        let text: Vec<f32> = (0..30).map(|i| 0.70 + (i % 3) as f32 * 0.01).collect();
        let image: Vec<f32> = (0..30).map(|i| 0.55 + (i % 3) as f32 * 0.002).collect();
        let scores: Vec<f32> = text.iter().chain(&image).copied().collect();
        let modality: Vec<Modality> = [Modality::Text; 30]
            .into_iter()
            .chain([Modality::Image; 30])
            .collect();
        let z = meaning(&scores, &modality, None);
        assert!(z[1].abs() < 1e-4 && z[31].abs() < 1e-4);
        assert!((z[2] / z[32] - 5.0).abs() < 0.01);
        let means = modality_means(&scores, &modality, None);
        assert!((means[Modality::Text.index()] - 0.71).abs() < 0.001);
        assert!((means[Modality::Image.index()] - 0.552).abs() < 0.001);
        assert!((means[Modality::Audio.index()] - 0.631).abs() < 0.001); // no audio vectors: the average of all
    }

    #[test]
    fn later_pages_are_scored_without_moving_the_scale() {
        let base: Vec<f32> = (0..30)
            .map(|i| 0.70 + (i % 3) as f32 * 0.01)
            .chain((0..30).map(|i| 0.55 + (i % 3) as f32 * 0.002))
            .collect();
        let modality: Vec<Modality> = [Modality::Text; 30]
            .into_iter()
            .chain([Modality::Image; 30])
            .collect();
        let book: Vec<f32> = (0..400)
            .map(|i| 0.60 + (i % 5) as f32 * 0.004)
            .chain([0.80])
            .collect();
        let z = meaning(&base, &modality, None);
        let all: Vec<f32> = base.iter().chain(&book).copied().collect();
        let all_modality: Vec<Modality> = modality
            .iter()
            .copied()
            .chain(std::iter::repeat_n(Modality::Text, book.len()))
            .collect();
        let sets: Vec<bool> = std::iter::repeat_n(true, 60)
            .chain(std::iter::repeat_n(false, 401))
            .collect();
        let with_book = meaning(&all, &all_modality, Some(&sets));
        for row in 0..60 {
            assert!((z[row] - with_book[row]).abs() < 1e-9);
        }
        assert!(with_book[460] > z.iter().copied().fold(f64::MIN, f64::max));
    }

    #[test]
    fn prompts_are_the_model_cards() {
        assert_eq!(prompts::query("x"), "task: search result | query: x");
        assert_eq!(prompts::code_query("x"), "task: code retrieval | query: x");
        assert_eq!(
            prompts::document(Some("a/b.py"), "t"),
            "title: a/b.py | text: t"
        );
        assert_eq!(prompts::document(Some(""), "t"), "title: none | text: t");
        assert_eq!(prompts::document(None, "t"), "title: none | text: t");
    }

    #[test]
    fn code_queries() {
        assert_eq!(
            code_query::text_of("code: retry with backoff").as_deref(),
            Some("retry with backoff")
        );
        assert_eq!(
            code_query::text_of("  Code:useDebounce").as_deref(),
            Some("useDebounce")
        );
        assert_eq!(code_query::text_of("code:").as_deref(), Some(""));
        assert_eq!(code_query::text_of("code review notes"), None);
        assert_eq!(code_query::text_of("the code: 1234"), None);
        assert_eq!(code_query::text_of("code:\u{301}x"), None);
    }
}
