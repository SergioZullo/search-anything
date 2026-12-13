//! How a search ranks files: `Searcher.search` of the Swift engine (Searcher.swift), the part that needs no index and no
//! encoder. Meaning is the cosine of a stretch's vector with the query's, put on one scale per query; words are the
//! share of the query's words a file holds; a file qualifies by standing out in meaning or by holding at least half of
//! the words, and its score is the meaning plus a bonus that grows with the words.
//!
//! The callers gather the numbers (the nearest vectors, the keyword matches); this module turns them into an order, the
//! same one the original gives.

use crate::swift;

/// Standard deviations above the average a stretch's cosine must be to count as a match by meaning (`zGate`).
pub const Z_GATE: f64 = 2.0;
/// How much finding the query's words counts against meaning (`Searcher.wordWeight`).
pub const WORD_WEIGHT: f64 = 2.0;
/// The same for code, whose words are everywhere (`Searcher.codeWordWeight`).
pub const CODE_WORD_WEIGHT: f64 = 1.0;
/// A file with at least this share of the query's words qualifies without standing out in meaning.
pub const COVERAGE_TO_QUALIFY: f64 = 0.5;
/// Added to a document's score when two or more of the query's words stand within [`NEAR_WINDOW`] words of each other in
/// one stretch. Not in the original (DECISIONS, 2026-12-13). Measured 2026-12-13 on a real folder where the one file
/// that says the query's three words together came 3rd behind files holding them apart: 1.0 lifted it to 2nd, 1.5 to
/// 1st, and the evals (synthetic, multilingual) did not move at 0.5 to 2.0. Not applied to code or to lookups.
pub const TOGETHER_BONUS: f64 = 1.5;
/// How many words may lie between the query's words for them to count as together (an FTS5 `NEAR` distance).
pub const NEAR_WINDOW: usize = 10;
/// The deviation is never taken as smaller than this (`Searcher.meaning`).
pub const MIN_DEVIATION: f64 = 0.02;

/// The scale of one query: what a cosine is measured from, and in what unit. Made from the sums over every vector the
/// query was scored against, which is all one modality in this engine (text), so each modality's average is the average
/// of all (`query::modality_means` with one group).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    /// The average cosine.
    pub mean: f64,
    /// The population standard deviation, at least [`MIN_DEVIATION`].
    pub deviation: f64,
}

impl Scale {
    /// From the count, the sum and the sum of squares of the cosines of all the vectors.
    pub fn from_sums(count: u64, sum: f64, sum_sq: f64) -> Scale {
        let n = count.max(1) as f64;
        let mean = sum / n;
        let variance = (sum_sq / n - mean * mean).max(0.0);
        Scale {
            mean,
            deviation: variance.sqrt().max(MIN_DEVIATION),
        }
    }

    /// How far above the average a cosine stands, in deviations (`Searcher.meaning`).
    pub fn z(&self, cosine: f32) -> f64 {
        (f64::from(cosine) - self.mean) / self.deviation
    }

    /// The cosine that is exactly `z` deviations above the average: what a scan must reach to find every row that
    /// qualifies.
    pub fn cosine_at(&self, z: f64) -> f64 {
        self.mean + z * self.deviation
    }
}

/// What the query's words are worth against its meaning: `(meaning, words)`. A lookup (codes, ids, numbers, an
/// identifier from code) weighs words double and meaning half.
pub fn weights(lookup: bool, word_weight: f64) -> (f64, f64) {
    if lookup {
        (0.5, word_weight * 2.0)
    } else {
        (1.0, word_weight)
    }
}

/// The share of the query's words a file holds, added up as the original adds it (`1 / patterns` for each one found), so
/// a share of exactly one half is one half here as well.
pub fn coverage(found: usize, patterns: usize) -> f64 {
    let mut share = 0.0;
    for _ in 0..found {
        share += 1.0 / patterns as f64;
    }
    share
}

/// A file the search has something to say about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    /// Whatever tells files apart and breaks ties: the lower one comes first (the original's file id).
    pub id: i64,
    /// How far its best stretch stands out, when it has a vector.
    pub z: Option<f64>,
    /// The share of the query's words it holds.
    pub coverage: f64,
    /// It is of a kind the query asked for ("pdf", "screenshot").
    pub hinted: bool,
    /// Two or more of the query's words stand close together in one stretch of it.
    pub together: bool,
    /// Where the word search put it (0 is best, by bm25), when it found it. Breaks ties only.
    pub keyword_rank: Option<usize>,
}

/// Whether a file is in the results at all: it stands out in meaning, or holds half of the words.
pub fn qualifies(c: &Candidate, gate: f64) -> bool {
    c.z.is_some_and(|z| z >= gate) || c.coverage >= COVERAGE_TO_QUALIFY
}

/// A file's score: meaning (never below zero), plus the words' bonus, plus one for the kind asked for.
pub fn score(c: &Candidate, lookup: bool, word_weight: f64) -> f64 {
    let (meaning, words) = weights(lookup, word_weight);
    let mut score = meaning * c.z.unwrap_or(0.0).max(0.0) + words * c.coverage.powf(1.5);
    if c.hinted {
        score += 1.0;
    }
    if c.together && !lookup {
        score += TOGETHER_BONUS;
    }
    score
}

/// The qualifying files, best first, at most `limit`: by score, then by the lower `id`.
pub fn rank(
    candidates: &[Candidate],
    lookup: bool,
    word_weight: f64,
    gate: f64,
    limit: usize,
) -> Vec<(Candidate, f64)> {
    let mut scored: Vec<(Candidate, f64)> = candidates
        .iter()
        .filter(|c| qualifies(c, gate))
        .map(|c| (*c, score(c, lookup, word_weight)))
        .collect();
    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then(
                a.0.keyword_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.0.keyword_rank.unwrap_or(usize::MAX)),
            )
            .then(a.0.id.cmp(&b.0.id))
    });
    scored.truncate(limit);
    scored
}

/// A hit points at the stretch that stood out in meaning, or at the one the words matched when nothing stood out
/// (`useMeaning` in `search`).
pub fn points_at_meaning(z: Option<f64>, gate: f64, has_words: bool) -> bool {
    z.is_some_and(|z| z >= gate || !has_words)
}

/// One line, at most `limit` characters, for result lists (`excerpt` in Extractors.swift): only the start is cleaned up,
/// white space becomes a space, and an ellipsis marks a cut.
pub fn excerpt(text: &str, limit: usize) -> String {
    let start = swift::prefix(text, limit.saturating_mul(8));
    let mut line = String::with_capacity(start.len());
    let mut in_space = false;
    for c in start.chars() {
        if c.is_whitespace() {
            if !in_space {
                line.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            line.push(c);
        }
    }
    let line = swift::trim_whitespaces(&line);
    if swift::count(line) > limit || start.len() < text.len() {
        format!("{}…", swift::prefix(line, limit))
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{Modality, meaning};

    fn scores(n: usize) -> Vec<f32> {
        // A fixed pseudo-random spread of cosines.
        let mut x: u32 = 12345;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                0.2 + (x >> 8) as f32 / (1u32 << 24) as f32 * 0.5
            })
            .collect()
    }

    #[test]
    fn the_scale_gives_the_same_z_as_the_original_meaning_over_all_scores() {
        for n in [5usize, 19, 20, 300, 5000] {
            let s = scores(n);
            let modality = vec![Modality::Text; n];
            let expected = meaning(&s, &modality, None);
            let (count, sum, sum_sq) = s.iter().fold((0u64, 0.0f64, 0.0f64), |(c, a, b), &x| {
                (c + 1, a + f64::from(x), b + f64::from(x) * f64::from(x))
            });
            let scale = Scale::from_sums(count, sum, sum_sq);
            for (i, &x) in s.iter().enumerate() {
                assert!((scale.z(x) - expected[i]).abs() < 1e-6, "n {n} row {i}");
            }
        }
    }

    #[test]
    fn cosine_at_inverts_z() {
        let scale = Scale::from_sums(4, 2.0, 1.2);
        let c = scale.cosine_at(2.0) as f32;
        assert!((scale.z(c) - 2.0).abs() < 1e-5);
    }

    #[test]
    fn one_half_of_the_words_is_one_half() {
        assert_eq!(coverage(1, 2), 0.5);
        assert!(coverage(1, 3) < COVERAGE_TO_QUALIFY && coverage(2, 3) >= COVERAGE_TO_QUALIFY);
    }

    fn c(id: i64, z: Option<f64>, coverage: f64) -> Candidate {
        Candidate {
            id,
            z,
            coverage,
            hinted: false,
            together: false,
            keyword_rank: None,
        }
    }

    #[test]
    fn a_file_must_stand_out_or_hold_half_the_words() {
        assert!(qualifies(&c(1, Some(2.0), 0.0), Z_GATE));
        assert!(qualifies(&c(1, Some(0.5), 0.5), Z_GATE));
        assert!(!qualifies(&c(1, Some(1.9), 0.4), Z_GATE));
        assert!(!qualifies(&c(1, None, 0.0), Z_GATE));
    }

    #[test]
    fn score_adds_meaning_words_and_the_kind_bonus() {
        let mut file = c(1, Some(3.0), 0.5);
        let plain = score(&file, false, WORD_WEIGHT);
        assert!((plain - (3.0 + 2.0 * 0.5f64.powf(1.5))).abs() < 1e-12);
        file.hinted = true;
        assert!((score(&file, false, WORD_WEIGHT) - plain - 1.0).abs() < 1e-12);
        // A lookup halves meaning and doubles the words.
        let lookup = score(&c(1, Some(3.0), 0.5), true, WORD_WEIGHT);
        assert!((lookup - (1.5 + 4.0 * 0.5f64.powf(1.5))).abs() < 1e-12);
    }

    #[test]
    fn words_together_add_the_bonus_to_documents_but_not_to_lookups() {
        let mut file = c(1, Some(3.0), 1.0);
        let apart = score(&file, false, WORD_WEIGHT);
        file.together = true;
        assert!((score(&file, false, WORD_WEIGHT) - apart - TOGETHER_BONUS).abs() < 1e-12);
        let lookup_apart = score(&c(1, Some(3.0), 1.0), true, WORD_WEIGHT);
        assert!((score(&file, true, WORD_WEIGHT) - lookup_apart).abs() < 1e-12);
    }

    #[test]
    fn words_together_lift_a_file_over_one_with_a_little_more_meaning() {
        let mut together = c(2, Some(3.25), 1.0);
        together.together = true;
        let apart = c(1, Some(4.26), 1.0);
        let ranked = rank(&[apart, together], false, WORD_WEIGHT, Z_GATE, 2);
        assert_eq!(ranked[0].0.id, 2);
    }

    #[test]
    fn equal_scores_go_to_the_better_word_match_before_the_lower_id() {
        let mut a = c(1, None, 1.0);
        let mut b = c(2, None, 1.0);
        a.keyword_rank = Some(5);
        b.keyword_rank = Some(0);
        let ranked = rank(&[a, b], false, WORD_WEIGHT, Z_GATE, 2);
        assert_eq!(ranked[0].0.id, 2);
    }

    #[test]
    fn a_negative_meaning_counts_as_nothing() {
        let s = score(&c(1, Some(-1.0), 1.0), false, CODE_WORD_WEIGHT);
        assert!((s - 1.0).abs() < 1e-12);
    }

    #[test]
    fn ties_go_to_the_lower_id_and_the_limit_cuts() {
        let files = [
            c(9, Some(2.5), 0.0),
            c(3, Some(2.5), 0.0),
            c(5, Some(4.0), 0.0),
            c(1, Some(0.1), 0.0),
        ];
        let ranked = rank(&files, false, WORD_WEIGHT, Z_GATE, 2);
        let ids: Vec<i64> = ranked.iter().map(|(f, _)| f.id).collect();
        assert_eq!(ids, [5, 3]);
    }

    #[test]
    fn meaning_is_pointed_at_unless_only_words_matched_and_it_did_not_stand_out() {
        assert!(points_at_meaning(Some(2.5), Z_GATE, true));
        assert!(!points_at_meaning(Some(1.0), Z_GATE, true));
        assert!(points_at_meaning(Some(1.0), Z_GATE, false));
        assert!(!points_at_meaning(None, Z_GATE, false));
    }

    #[test]
    fn an_excerpt_is_one_line_and_marks_a_cut() {
        assert_eq!(excerpt("a  b\n\tc", 20), "a b c");
        assert_eq!(excerpt(&"x".repeat(30), 10), format!("{}…", "x".repeat(10)));
    }
}
