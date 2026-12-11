//! The arithmetic of a generation, without a model: how much of the context the prompt may take, cutting a text in the
//! middle, choosing a token from scores, noticing a loop, the words of the chat template.
use crate::error::Error;

/// Most tokens one answer may have. A summary is a few dozen; this is the bound that cannot be exceeded by mistake.
pub const MAX_OUTPUT_TOKENS: u32 = 1024;

/// Most tokens the context may hold: the memory of the context grows with it (the model's own limit, 262,144 for the
/// Qwen3.5 models, would be tens of gigabytes).
pub const MAX_CONTEXT_TOKENS: u32 = 16_384;

/// Most tokens in one batch (`GeneratorOptions::batch_tokens`): the compute buffers grow with it.
pub const MAX_BATCH_TOKENS: u32 = 2048;

/// Most bytes the system text may have.
pub const MAX_SYSTEM_BYTES: usize = 16 * 1024;

/// Most stop strings, and the longest one (bytes).
pub const MAX_STOP_STRINGS: usize = 8;
/// See [`MAX_STOP_STRINGS`].
pub const MAX_STOP_BYTES: usize = 64;

/// Most bytes of user text that one token is assumed to cover when deciding how much of a huge text is worth
/// tokenising. Code is about 3 to 4 bytes a token; 16 only fails for runs of white space and long repeats, which is
/// text that would be cut anyway. A text of more bytes than the room allows at this rate is cut by bytes first (or
/// refused), so tokenising never takes time in proportion to a text of any size.
pub const MAX_BYTES_PER_TOKEN: usize = 16;

/// Most bytes of one text that the public tokenising calls accept: what a prompt can hold at [`MAX_BYTES_PER_TOKEN`]
/// bytes to a token in the largest context. `Generator::prompt` cuts a longer text before it tokenises it.
pub const MAX_TEXT_BYTES: usize = MAX_BYTES_PER_TOKEN * MAX_CONTEXT_TOKENS as usize;

/// Most bytes of text an answer may reach. A token's text can be as long as the vocabulary's longest, so the number of
/// tokens alone does not bound it; Qwen's longest token is about a hundred bytes, so this never ends a real answer. The
/// answer ends (as if it were at its token limit) at the first token that makes it this long or longer.
pub const MAX_ANSWER_BYTES: usize = 256 * 1024;

/// Whether an answer of `bytes` bytes of text is as long as one may be.
pub(crate) fn answer_is_full(bytes: usize) -> bool {
    bytes >= MAX_ANSWER_BYTES
}

/// Fewest tokens of user text the prompt must have room for.
pub const MIN_USER_TOKENS: usize = 16;

/// What the prompt may use of a context of `context` tokens when the answer may be `max_tokens` long: all that the
/// answer does not need, but never less than half (so a long answer asked for cannot squeeze the question out; the
/// answer then ends when the context is full).
pub(crate) fn prompt_budget(context: usize, max_tokens: usize) -> usize {
    context.saturating_sub(max_tokens).max(context / 2)
}

/// What the user text becomes when it does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// The middle is left out, with a marker where; the start and the end are kept.
    CutMiddle,
    /// The request fails with [`Error::PromptTooLong`].
    Refuse,
}

/// Keeps at most `allowed` of `tokens`: the first half, `marker`, the last half. Returns how many tokens were left out
/// (not counting the marker).
pub(crate) fn cut_middle(tokens: &mut Vec<i32>, allowed: usize, marker: &[i32]) -> usize {
    let total = tokens.len();
    if total <= allowed {
        return 0;
    }
    // A marker as long as the room would leave no text at all.
    let marker = if marker.len() < allowed { marker } else { &[] };
    let keep = allowed - marker.len();
    let head = keep.div_ceil(2);
    let tail = keep / 2;
    let mut cut = Vec::with_capacity(allowed);
    cut.extend_from_slice(&tokens[..head]);
    cut.extend_from_slice(marker);
    cut.extend_from_slice(&tokens[total - tail..]);
    *tokens = cut;
    total - keep
}

/// Cuts `text` to at most `max` bytes by taking the start and the end, on character boundaries, and putting `marker`
/// between. Returns the text unchanged when it is short enough.
pub(crate) fn cut_text_middle(text: &str, max: usize, marker: &str) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(marker.len());
    let mut head_end = keep.div_ceil(2);
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - keep / 2;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let mut cut = String::with_capacity(max);
    cut.push_str(&text[..head_end]);
    cut.push_str(marker);
    cut.push_str(&text[tail_start..]);
    cut
}

/// Why picking a token failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickFault {
    /// A score is not a number or is infinite upwards.
    NotFinite,
    /// Every token is banned or has no score.
    NoCandidate,
}

impl From<PickFault> for Error {
    fn from(fault: PickFault) -> Error {
        match fault {
            PickFault::NotFinite => Error::LogitsNotUsable("a score is not a finite number"),
            PickFault::NoCandidate => Error::LogitsNotUsable("every token is banned"),
        }
    }
}

/// The token with the highest score, after the repeat penalty and with the banned tokens left out. Ties go to the
/// lowest token number, so the same scores always give the same token. `scratch` is room for a copy of the scores,
/// reused between calls so that nothing is allocated per token.
pub(crate) fn pick(
    scores: &[f32],
    banned: &[i32],
    recent: &[i32],
    penalty: f32,
    scratch: &mut Vec<f32>,
) -> Result<i32, PickFault> {
    // A score that is not a number would never win a comparison and so would vanish without a word.
    if scores.iter().any(|s| s.is_nan() || *s == f32::INFINITY) {
        return Err(PickFault::NotFinite);
    }
    scratch.clear();
    scratch.extend_from_slice(scores);
    if penalty != 1.0 {
        for (i, &token) in recent.iter().enumerate() {
            // Once per token, however often it was seen.
            if recent[..i].contains(&token) {
                continue;
            }
            if let Some(score) = usize::try_from(token).ok().and_then(|t| scratch.get_mut(t)) {
                *score = if *score > 0.0 {
                    *score / penalty
                } else {
                    *score * penalty
                };
            }
        }
    }
    for &token in banned {
        if let Some(score) = usize::try_from(token).ok().and_then(|t| scratch.get_mut(t)) {
            *score = f32::NEG_INFINITY;
        }
    }
    let mut best: Option<(usize, f32)> = None;
    for (index, &score) in scratch.iter().enumerate() {
        if score == f32::NEG_INFINITY {
            continue;
        }
        // Strictly greater: of equal scores the first, which is the lowest token number, stays.
        if best.is_none_or(|(_, top)| score > top) {
            best = Some((index, score));
        }
    }
    let (index, _) = best.ok_or(PickFault::NoCandidate)?;
    i32::try_from(index).map_err(|_| PickFault::NoCandidate)
}

/// Notices an answer that has started to say the same thing over and over.
#[derive(Debug, Default)]
pub(crate) struct LoopGuard {
    /// The last tokens of the answer, at most twice [`LOOP_WINDOW`].
    tokens: Vec<i32>,
}

/// The longest block of tokens that counts as a repeat (48), times the 3 times it must come back.
const LOOP_WINDOW: usize = 144;

impl LoopGuard {
    /// Adds a token; true when the answer now ends in a block of tokens (1 to 48 long) repeated back to back at least
    /// 3 times and over at least 12 tokens.
    pub(crate) fn push(&mut self, token: i32) -> bool {
        self.tokens.push(token);
        if self.tokens.len() > 2 * LOOP_WINDOW {
            let extra = self.tokens.len() - LOOP_WINDOW;
            self.tokens.drain(..extra);
        }
        let len = self.tokens.len();
        (1..=48).any(|block| {
            let need = block * 3.max(12usize.div_ceil(block));
            len >= need
                && (0..need - block)
                    .all(|i| self.tokens[len - 1 - i] == self.tokens[len - 1 - i - block])
        })
    }
}

/// The words around the texts, as the model's own template writes them (ChatML, with thinking off).
pub(crate) mod chat {
    /// Opens the system turn.
    pub(crate) const SYSTEM_OPEN: &str = "<|im_start|>system\n";
    /// Closes a turn.
    pub(crate) const CLOSE: &str = "<|im_end|>\n";
    /// Opens the user turn.
    pub(crate) const USER_OPEN: &str = "<|im_start|>user\n";
    /// Opens the assistant's turn with an empty thinking block, as the template does when thinking is off.
    pub(crate) const ASSISTANT_OPEN: &str = "<|im_start|>assistant\n<think>\n\n</think>\n\n";

    /// Whether a template's Jinja source (from the model file) is the one these words come from.
    ///
    /// It must write the same words as ours, trim the texts, close the generation prompt with an empty thinking block
    /// unless thinking is asked for, and not ask for it by default (read from the Qwen3.5 files, 2026-12-11). The
    /// source spells a line break as a backslash and an n, which is what is looked for.
    pub(crate) fn template_agrees(source: &str) -> bool {
        [
            "'<|im_start|>system\\n'",
            "'<|im_start|>' + message.role + '\\n' + content + '<|im_end|>' + '\\n'",
            "|trim",
            "{{- '<|im_start|>assistant\\n' }}",
            "enable_thinking is defined and enable_thinking is true",
            "{{- '<think>\\n\\n</think>\\n\\n' }}",
        ]
        .iter()
        .all(|part| source.contains(part))
    }

    /// The whole prompt as text, to check against the model's own template; the generator tokenises the fixed words
    /// and the two texts apart, so that nothing in a text can be read as one of the fixed words. Without a system text
    /// there is no system turn.
    pub(crate) fn render(system: &str, user: &str) -> String {
        // The template trims both texts.
        let (system, user) = (system.trim(), user.trim());
        let mut text = String::new();
        if !system.is_empty() {
            text.push_str(SYSTEM_OPEN);
            text.push_str(system);
            text.push_str(CLOSE);
        }
        text.push_str(USER_OPEN);
        text.push_str(user);
        text.push_str(CLOSE);
        text.push_str(ASSISTANT_OPEN);
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_gets_what_the_answer_does_not_need() {
        assert_eq!(prompt_budget(4096, 256), 3840);
    }

    #[test]
    fn the_prompt_gets_at_least_half() {
        assert_eq!(prompt_budget(1024, 1000), 512);
    }

    #[test]
    fn cutting_in_the_middle_keeps_start_and_end() {
        let mut tokens: Vec<i32> = (0..100).collect();
        let left_out = cut_middle(&mut tokens, 20, &[-1, -2]);
        assert_eq!(left_out, 82);
        assert_eq!(tokens.len(), 20);
        assert_eq!(&tokens[..9], &(0..9).collect::<Vec<_>>()[..]);
        assert_eq!(&tokens[9..11], &[-1, -2]);
        assert_eq!(&tokens[11..], &(91..100).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn cutting_leaves_a_short_text_alone() {
        let mut tokens: Vec<i32> = (0..10).collect();
        assert_eq!(cut_middle(&mut tokens, 10, &[-1]), 0);
        assert_eq!(tokens, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn cutting_with_no_room_for_the_marker_keeps_only_text() {
        let mut tokens: Vec<i32> = (0..10).collect();
        let left_out = cut_middle(&mut tokens, 2, &[-1, -2, -3]);
        assert_eq!(tokens.len(), 2);
        assert_eq!(left_out, 8);
        assert!(!tokens.iter().any(|&t| t < 0));
    }

    #[test]
    fn cutting_text_by_bytes_keeps_whole_characters() {
        let text = "é".repeat(100);
        let cut = cut_text_middle(&text, 21, "..");
        assert!(cut.len() <= 21);
        assert!(cut.contains(".."));
        assert!(cut.starts_with('é') && cut.ends_with('é'));
    }

    #[test]
    fn cutting_short_text_by_bytes_changes_nothing() {
        assert_eq!(cut_text_middle("hello", 5, ".."), "hello");
    }

    #[test]
    fn the_highest_score_wins() {
        let mut scratch = Vec::new();
        assert_eq!(pick(&[0.1, 2.0, 1.0], &[], &[], 1.0, &mut scratch), Ok(1));
    }

    #[test]
    fn a_tie_goes_to_the_lowest_token() {
        let mut scratch = Vec::new();
        assert_eq!(pick(&[1.0, 3.0, 3.0], &[], &[], 1.0, &mut scratch), Ok(1));
    }

    #[test]
    fn a_banned_token_is_not_chosen() {
        let mut scratch = Vec::new();
        assert_eq!(pick(&[0.1, 2.0, 1.0], &[1], &[], 1.0, &mut scratch), Ok(2));
    }

    #[test]
    fn the_penalty_lowers_a_positive_score_and_raises_a_negative_one_away_from_zero() {
        let mut scratch = Vec::new();
        // token 1 scores 2.0 and was seen: 2.0 / 2.0 = 1.0, so token 2 (1.5) wins.
        assert_eq!(pick(&[0.1, 2.0, 1.5], &[], &[1], 2.0, &mut scratch), Ok(2));
        // negative: -1.0 * 2.0 = -2.0, below token 0's -1.5.
        assert_eq!(pick(&[-1.5, -1.0], &[], &[1], 2.0, &mut scratch), Ok(0));
    }

    #[test]
    fn a_token_seen_twice_is_penalised_once() {
        let mut scratch = Vec::new();
        // 3.0 / 2.0 = 1.5 (once); twice would be 0.75 and token 0 (1.0) would win.
        assert_eq!(pick(&[1.0, 3.0], &[], &[1, 1], 2.0, &mut scratch), Ok(1));
    }

    #[test]
    fn a_token_number_out_of_range_in_the_history_is_ignored() {
        let mut scratch = Vec::new();
        assert_eq!(pick(&[1.0, 2.0], &[], &[-1, 99], 2.0, &mut scratch), Ok(1));
    }

    #[test]
    fn a_score_that_is_not_a_number_is_a_fault() {
        let mut scratch = Vec::new();
        assert_eq!(
            pick(&[1.0, f32::NAN], &[], &[], 1.0, &mut scratch),
            Err(PickFault::NotFinite)
        );
    }

    #[test]
    fn a_score_of_plus_infinity_is_a_fault() {
        let mut scratch = Vec::new();
        assert_eq!(
            pick(&[f32::INFINITY, 1.0], &[], &[], 1.0, &mut scratch),
            Err(PickFault::NotFinite)
        );
    }

    #[test]
    fn minus_infinity_is_a_score_that_loses() {
        let mut scratch = Vec::new();
        assert_eq!(
            pick(&[f32::NEG_INFINITY, -5.0], &[], &[], 1.0, &mut scratch),
            Ok(1)
        );
    }

    #[test]
    fn nothing_to_choose_is_a_fault() {
        let mut scratch = Vec::new();
        assert_eq!(
            pick(&[1.0, 2.0], &[0, 1], &[], 1.0, &mut scratch),
            Err(PickFault::NoCandidate)
        );
    }

    #[test]
    fn no_scores_is_a_fault() {
        let mut scratch = Vec::new();
        assert_eq!(
            pick(&[], &[], &[], 1.0, &mut scratch),
            Err(PickFault::NoCandidate)
        );
    }

    #[test]
    fn scratch_keeps_its_room_between_calls() {
        let mut scratch = Vec::new();
        let scores = vec![0.5f32; 1000];
        let _ = pick(&scores, &[], &[], 1.0, &mut scratch);
        let capacity = scratch.capacity();
        let _ = pick(&scores, &[], &[], 1.0, &mut scratch);
        assert_eq!(scratch.capacity(), capacity);
    }

    #[test]
    fn a_block_repeated_three_times_is_a_loop() {
        let mut guard = LoopGuard::default();
        let hits: Vec<bool> = [1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4]
            .iter()
            .map(|&t| guard.push(t))
            .collect();
        assert_eq!(hits.iter().position(|&h| h), Some(11));
    }

    #[test]
    fn a_block_repeated_twice_is_not_a_loop() {
        let mut guard = LoopGuard::default();
        assert!(![1, 2, 3, 4, 1, 2, 3, 4].iter().any(|&t| guard.push(t)));
    }

    #[test]
    fn one_token_repeated_needs_twelve_in_a_row() {
        let mut guard = LoopGuard::default();
        let hits: Vec<bool> = (0..12).map(|_| guard.push(7)).collect();
        assert_eq!(hits.iter().position(|&h| h), Some(11));
    }

    #[test]
    fn text_with_no_repeat_is_never_a_loop() {
        let mut guard = LoopGuard::default();
        assert!(!(0..500).any(|t| guard.push(t)));
    }

    #[test]
    fn the_texts_are_trimmed_as_the_template_does() {
        assert_eq!(chat::render("  S\n", "\n\tU  "), chat::render("S", "U"));
    }

    #[test]
    fn a_system_text_of_white_space_is_no_system_text() {
        assert_eq!(chat::render(" \n", "U"), chat::render("", "U"));
    }

    #[test]
    fn the_qwen_template_is_recognised() {
        let source = "{{- '<|im_start|>system\\n' + content + '<|im_end|>\\n' }} '<|im_start|>' + message.role + '\\n' + content + '<|im_end|>' + '\\n' |trim {{- '<|im_start|>assistant\\n' }} {%- if enable_thinking is defined and enable_thinking is true %} {{- '<think>\\n\\n</think>\\n\\n' }}";
        assert!(chat::template_agrees(source));
    }

    #[test]
    fn a_template_that_thinks_by_default_is_not_recognised() {
        assert!(!chat::template_agrees(
            "{{- '<|im_start|>assistant\\n<think>\\n' }}"
        ));
    }

    #[test]
    fn without_a_system_text_there_is_no_system_turn() {
        assert_eq!(
            chat::render("", "U"),
            "<|im_start|>user\nU<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        );
    }

    #[test]
    fn the_template_opens_the_assistant_turn_with_thinking_off() {
        assert_eq!(
            chat::render("S", "U"),
            "<|im_start|>system\nS<|im_end|>\n<|im_start|>user\nU<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        );
    }

    #[test]
    fn an_answer_is_full_at_the_limit_and_not_before() {
        assert!(!answer_is_full(MAX_ANSWER_BYTES - 1));
        assert!(answer_is_full(MAX_ANSWER_BYTES));
        assert!(answer_is_full(MAX_ANSWER_BYTES + 1));
    }

    #[test]
    fn the_text_limit_is_what_the_largest_prompt_holds() {
        assert_eq!(MAX_TEXT_BYTES, 256 * 1024);
    }
}
