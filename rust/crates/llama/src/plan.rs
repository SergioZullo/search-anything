//! The packing and truncation rules, with no model in them.

/// Decides which texts share one `llama_process` call. Swift's rule (`LlamaEmbedder.embedTexts`): a text starts a new
/// batch when the batch already holds the most sequences, or when its tokens would not fit in the context.
#[derive(Debug, Clone)]
pub(crate) struct Packer {
    max_tokens: usize,
    max_sequences: usize,
    sequences: usize,
    tokens: usize,
}

impl Packer {
    pub(crate) fn new(max_tokens: usize, max_sequences: usize) -> Packer {
        Packer {
            max_tokens,
            max_sequences,
            sequences: 0,
            tokens: 0,
        }
    }

    /// Whether a text of `len` tokens may join the batch.
    pub(crate) fn fits(&self, len: usize) -> bool {
        self.sequences < self.max_sequences && self.tokens + len <= self.max_tokens
    }

    /// Adds a text of `len` tokens; returns its sequence number in the batch.
    pub(crate) fn push(&mut self, len: usize) -> usize {
        self.sequences += 1;
        self.tokens += len;
        self.sequences - 1
    }

    pub(crate) fn sequences(&self) -> usize {
        self.sequences
    }

    pub(crate) fn tokens(&self) -> usize {
        self.tokens
    }
}

/// Cuts `tokens` to `max` as `LlamaEmbedder.tokenize` does: when there are more than `max`, keep the first `max - 1` and
/// close with `eos`. Returns whether it cut.
pub(crate) fn truncate(tokens: &mut Vec<i32>, max: usize, eos: i32) -> bool {
    if tokens.len() <= max {
        return false;
    }
    tokens.truncate(max.saturating_sub(1));
    tokens.push(eos);
    true
}

/// Tokens beyond `max_tokens` that the byte budget still keeps, so that the cut does not fall where it could change a kept
/// token (a merge near the cut can depend on text after it).
pub(crate) const MARGIN_TOKENS: usize = 16;

/// How many bytes of a text can matter for its first `max_tokens` tokens: no token spells more than `max_piece` bytes,
/// so `max_tokens + MARGIN_TOKENS` tokens never reach past this.
pub(crate) fn byte_budget(max_piece: usize, max_tokens: usize) -> usize {
    max_piece.saturating_mul(max_tokens.saturating_add(MARGIN_TOKENS))
}

/// The longest prefix of `text` within `budget` bytes that ends on a character boundary.
pub(crate) fn cut_to_budget(text: &str, budget: usize) -> &str {
    if text.len() <= budget {
        return text;
    }
    let mut end = budget;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Bytes of text the first tokenising attempt takes per token of context. Ordinary text is about 4 bytes a token, so
/// this is enough for most texts the first time; the limit doubles up to the budget when it is not.
pub(crate) const FIRST_TRY_BYTES_PER_TOKEN: usize = 8;

/// The byte limit of the first tokenising attempt.
pub(crate) fn first_limit(max_tokens: usize, budget: usize) -> usize {
    max_tokens
        .saturating_mul(FIRST_TRY_BYTES_PER_TOKEN)
        .min(budget)
}

/// The byte limit of the attempt after one at `limit` that did not give enough tokens.
pub(crate) fn next_limit(limit: usize, budget: usize) -> usize {
    limit.saturating_mul(2).min(budget)
}

/// Whether `tokens` tokens, got from a prefix of the text, are enough to be sure of the first `max_tokens`: that many,
/// and `MARGIN_TOKENS` more after them, so the end of the prefix is far from every kept token.
pub(crate) fn enough_tokens(tokens: usize, max_tokens: usize) -> bool {
    tokens >= max_tokens.saturating_add(MARGIN_TOKENS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the packer over token counts the way the encoder does and returns the sequence counts of each batch.
    fn plan(counts: &[usize], max_tokens: usize, max_sequences: usize) -> Vec<Vec<usize>> {
        let mut batches: Vec<Vec<usize>> = Vec::new();
        let mut packer = Packer::new(max_tokens, max_sequences);
        let mut current: Vec<usize> = Vec::new();
        for (i, &n) in counts.iter().enumerate() {
            if !current.is_empty() && !packer.fits(n) {
                batches.push(std::mem::take(&mut current));
                packer = Packer::new(max_tokens, max_sequences);
            }
            packer.push(n);
            current.push(i);
        }
        if !current.is_empty() {
            batches.push(current);
        }
        batches
    }

    #[test]
    fn small_texts_share_a_batch_up_to_the_sequence_limit() {
        let batches = plan(&[5; 20], 2048, 16);
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![16, 4]
        );
    }

    #[test]
    fn a_text_that_would_overflow_the_context_starts_a_new_batch() {
        let batches = plan(&[1000, 1000, 100], 2048, 16);
        assert_eq!(batches, vec![vec![0, 1], vec![2]]);
    }

    #[test]
    fn a_text_that_fills_the_context_exactly_still_fits() {
        assert_eq!(plan(&[1000, 1048], 2048, 16), vec![vec![0, 1]]);
    }

    #[test]
    fn one_token_over_starts_a_new_batch() {
        assert_eq!(plan(&[1000, 1049], 2048, 16), vec![vec![0], vec![1]]);
    }

    #[test]
    fn a_text_as_long_as_the_context_goes_alone() {
        assert_eq!(plan(&[2048, 1], 2048, 16), vec![vec![0], vec![1]]);
    }

    #[test]
    fn an_empty_list_has_no_batches() {
        assert!(plan(&[], 2048, 16).is_empty());
    }

    #[test]
    fn push_numbers_the_sequences_from_zero_and_counts_tokens() {
        let mut p = Packer::new(100, 4);
        assert_eq!(
            (p.push(10), p.push(20), p.sequences(), p.tokens()),
            (0, 1, 2, 30)
        );
    }

    #[test]
    fn exactly_the_limit_of_tokens_is_kept_whole() {
        let mut t: Vec<i32> = (0..8).collect();
        assert!(!truncate(&mut t, 8, 1));
        assert_eq!(t.len(), 8);
    }

    #[test]
    fn one_token_over_is_cut_to_max_minus_one_plus_eos() {
        let mut t: Vec<i32> = (10..19).collect(); // 9 tokens
        assert!(truncate(&mut t, 8, 1));
        assert_eq!(t, vec![10, 11, 12, 13, 14, 15, 16, 1]);
    }

    #[test]
    fn a_long_text_is_cut_to_exactly_max() {
        let mut t: Vec<i32> = (0..5000).collect();
        truncate(&mut t, 2048, 1);
        assert_eq!(t.len(), 2048);
    }

    #[test]
    fn budget_is_longest_piece_times_tokens_plus_margin() {
        assert_eq!(byte_budget(10, 100), 10 * (100 + MARGIN_TOKENS));
    }

    #[test]
    fn budget_does_not_overflow() {
        assert_eq!(byte_budget(usize::MAX, 2), usize::MAX);
    }

    #[test]
    fn a_short_text_is_left_whole() {
        assert_eq!(cut_to_budget("abc", 10), "abc");
    }

    #[test]
    fn a_long_text_is_cut_to_the_budget() {
        assert_eq!(cut_to_budget("abcdef", 4), "abcd");
    }

    #[test]
    fn the_cut_never_splits_a_character() {
        // "é" is 2 bytes, so a budget of 3 in "aéé" must stop after "aé" (3 bytes) and a budget of 2 after "a".
        assert_eq!(cut_to_budget("aéé", 3), "aé");
        assert_eq!(cut_to_budget("aéé", 2), "a");
    }

    #[test]
    fn the_cut_handles_four_byte_characters() {
        assert_eq!(cut_to_budget("😀😀", 7), "😀");
    }

    #[test]
    fn a_budget_of_zero_gives_nothing() {
        assert_eq!(cut_to_budget("abc", 0), "");
    }

    #[test]
    fn the_first_try_is_a_few_bytes_a_token() {
        assert_eq!(first_limit(100, 1_000_000), 100 * FIRST_TRY_BYTES_PER_TOKEN);
    }

    #[test]
    fn the_first_try_never_passes_the_budget() {
        assert_eq!(first_limit(100, 50), 50);
    }

    #[test]
    fn the_limit_doubles_up_to_the_budget() {
        assert_eq!((next_limit(100, 1000), next_limit(600, 1000)), (200, 1000));
    }

    #[test]
    fn exactly_max_plus_margin_tokens_is_enough() {
        assert!(enough_tokens(100 + MARGIN_TOKENS, 100));
    }

    #[test]
    fn one_token_less_is_not_enough() {
        assert!(!enough_tokens(100 + MARGIN_TOKENS - 1, 100));
    }
}
