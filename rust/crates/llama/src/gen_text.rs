//! What happens to the text a model writes before anyone sees it: tokens' bytes into whole characters, stop strings, a
//! limit on sentences. No model in here, so all of it is tested without one.

/// Why [`Filter`] ended the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cut {
    /// One of the stop strings appeared (it is not part of the text).
    StopString,
    /// The text has as many sentences as were asked for.
    SentenceLimit,
}

/// Text released by one [`Filter::push`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Pushed {
    /// Text that is final: it will not be taken back.
    pub(crate) text: String,
    /// Set when the text ended with this push; nothing is released after it.
    pub(crate) cut: Option<Cut>,
}

/// Turns the bytes of tokens into text, in order.
///
/// A token's bytes may end in the middle of a character, so incomplete bytes wait for the next token; bytes that can
/// never be a character become U+FFFD. With stop strings, the last `longest stop - 1` bytes are held back until they
/// cannot start one. Nothing grows without a bound: held text is at most a stop string long, waiting bytes at most 3.
#[derive(Debug)]
pub(crate) struct Filter {
    /// Bytes of a character that has not ended yet (at most 3).
    waiting: Vec<u8>,
    /// Text that may still turn out to start a stop string.
    held: String,
    stops: Vec<String>,
    /// Bytes to hold back: the longest stop string minus one.
    hold: usize,
    sentences: Option<Sentences>,
    finished: bool,
}

impl Filter {
    /// `stops` must not hold an empty string (the request checks that).
    pub(crate) fn new(stops: &[&str], max_sentences: Option<u32>) -> Filter {
        let hold = stops
            .iter()
            .map(|s| s.len().saturating_sub(1))
            .max()
            .unwrap_or(0);
        Filter {
            waiting: Vec::new(),
            held: String::new(),
            stops: stops.iter().map(|s| (*s).to_string()).collect(),
            hold,
            sentences: max_sentences.map(Sentences::new),
            finished: false,
        }
    }

    /// Adds the bytes of one token and returns what can be shown now.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Pushed {
        if self.finished {
            return Pushed::default();
        }
        let text = self.complete_characters(bytes);
        self.held.push_str(&text);
        if let Some(at) = self.earliest_stop() {
            self.held.truncate(at);
            let before = std::mem::take(&mut self.held);
            return self.release(before, true);
        }
        let mut safe = self.held.len().saturating_sub(self.hold);
        while !self.held.is_char_boundary(safe) {
            safe -= 1;
        }
        let ready: String = self.held.drain(..safe).collect();
        self.release(ready, false)
    }

    /// The end of the text without a stop string: what is held, and what is waiting (as U+FFFD, since it never
    /// became a character).
    pub(crate) fn finish(&mut self) -> Pushed {
        if self.finished {
            return Pushed::default();
        }
        let mut rest = std::mem::take(&mut self.held);
        if !self.waiting.is_empty() {
            rest.push('\u{FFFD}');
        }
        self.release(rest, false)
    }

    /// Hands out `text`, cutting it where the sentence limit is reached, and ends the filter when it was cut.
    fn release(&mut self, mut text: String, stop_string: bool) -> Pushed {
        let mut cut = None;
        if let Some(sentences) = self.sentences.as_mut()
            && let Some(end) = sentences.feed(&text)
        {
            text.truncate(end);
            cut = Some(Cut::SentenceLimit);
        }
        if cut.is_none() && stop_string {
            cut = Some(Cut::StopString);
        }
        if cut.is_some() {
            self.finished = true;
            self.held.clear();
            self.waiting.clear();
        }
        Pushed { text, cut }
    }

    fn earliest_stop(&self) -> Option<usize> {
        self.stops
            .iter()
            .filter_map(|s| self.held.find(s.as_str()))
            .min()
    }

    /// The characters that `bytes` complete, together with what was waiting. An incomplete character at the end waits
    /// for the next call; a byte that cannot be part of any character is U+FFFD.
    fn complete_characters(&mut self, bytes: &[u8]) -> String {
        self.waiting.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.waiting) {
                Ok(all) => {
                    out.push_str(all);
                    self.waiting.clear();
                    return out;
                }
                Err(error) => {
                    let good = error.valid_up_to();
                    match std::str::from_utf8(&self.waiting[..good]) {
                        Ok(valid) => out.push_str(valid),
                        // `valid_up_to` says these bytes are valid; if that were ever wrong, losing them loudly is
                        // better than guessing.
                        Err(_) => out.push('\u{FFFD}'),
                    }
                    match error.error_len() {
                        Some(bad) => {
                            out.push('\u{FFFD}');
                            self.waiting.drain(..good + bad);
                        }
                        // The bytes after `good` are the start of a character: wait for the rest (at most 3 bytes).
                        None => {
                            self.waiting.drain(..good);
                            return out;
                        }
                    }
                }
            }
        }
    }
}

/// Counts sentence ends in text that arrives in pieces.
///
/// A sentence ends at white space after `.`, `!` or `?` (and any closing quotes or brackets), except after an
/// abbreviation or a list number. It is a rule of thumb for short prose, not a parser: it is for cutting a model's
/// answer off, never for reading text.
#[derive(Debug)]
struct Sentences {
    limit: u32,
    seen: u32,
    /// The characters since the last white space, the last 128 bytes of them.
    word: String,
}

impl Sentences {
    fn new(limit: u32) -> Sentences {
        Sentences {
            limit,
            seen: 0,
            word: String::new(),
        }
    }

    /// Feeds text; returns the byte index in it where the text should end, when the limit was reached.
    fn feed(&mut self, text: &str) -> Option<usize> {
        for (index, c) in text.char_indices() {
            if c.is_whitespace() {
                if ends_sentence(&self.word) {
                    self.seen += 1;
                    if self.seen >= self.limit {
                        return Some(index);
                    }
                }
                self.word.clear();
            } else {
                self.word.push(c);
                if self.word.len() > 128
                    && let Some((second, _)) = self.word.char_indices().nth(1)
                {
                    self.word.drain(..second);
                }
            }
        }
        None
    }
}

/// Whether `word` (the characters before a white space) ends a sentence.
fn ends_sentence(word: &str) -> bool {
    let core = word.trim_end_matches(['"', '\'', ')', ']', '\u{201D}', '\u{2019}', '*']);
    match core.chars().last() {
        Some('!' | '?') => true,
        Some('.') => !is_abbreviation(core),
        _ => false,
    }
}

/// `word` ends in a full stop that does not end a sentence: "e.g.", "etc.", "U.S.", "A." or a list number "3.".
fn is_abbreviation(word: &str) -> bool {
    const ABBREVIATIONS: [&str; 10] = [
        "etc", "vs", "approx", "fig", "no", "dr", "mr", "mrs", "ms", "inc",
    ];
    let stem = word.trim_end_matches('.').to_lowercase();
    if stem.is_empty() {
        return false;
    }
    let list_number = stem.len() <= 2 && stem.chars().all(|c| c.is_ascii_digit());
    let single_letter = stem.chars().count() == 1 && stem.chars().all(char::is_alphabetic);
    let initials = stem.contains('.') && stem.split('.').all(|part| part.chars().count() <= 1);
    list_number || single_letter || initials || ABBREVIATIONS.contains(&stem.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(filter: &mut Filter, pieces: &[&[u8]]) -> (String, Option<Cut>) {
        let mut text = String::new();
        for piece in pieces {
            let out = filter.push(piece);
            text.push_str(&out.text);
            if out.cut.is_some() {
                return (text, out.cut);
            }
        }
        let last = filter.finish();
        text.push_str(&last.text);
        (text, last.cut)
    }

    #[test]
    fn plain_text_passes_through() {
        let mut f = Filter::new(&[], None);
        assert_eq!(run(&mut f, &[b"Hello ", b"world"]).0, "Hello world");
    }

    #[test]
    fn a_character_split_between_tokens_is_whole_when_shown() {
        // "é" is C3 A9.
        let mut f = Filter::new(&[], None);
        let first = f.push(&[b'a', 0xC3]);
        assert_eq!(first.text, "a");
        assert_eq!(f.push(&[0xA9, b'b']).text, "éb");
    }

    #[test]
    fn a_four_byte_character_split_in_three_is_whole() {
        // U+1F600 is F0 9F 98 80.
        let mut f = Filter::new(&[], None);
        let (text, _) = run(&mut f, &[&[0xF0], &[0x9F, 0x98], &[0x80]]);
        assert_eq!(text, "\u{1F600}");
    }

    #[test]
    fn a_byte_that_cannot_start_a_character_becomes_the_replacement_character() {
        let mut f = Filter::new(&[], None);
        assert_eq!(run(&mut f, &[&[b'a', 0xFF, b'b']]).0, "a\u{FFFD}b");
    }

    #[test]
    fn a_character_cut_short_by_the_next_byte_is_replaced_and_the_next_byte_kept() {
        // C3 then 'x': C3 starts a two-byte character that 'x' does not finish.
        let mut f = Filter::new(&[], None);
        assert_eq!(run(&mut f, &[&[0xC3], b"x"]).0, "\u{FFFD}x");
    }

    #[test]
    fn bytes_left_incomplete_at_the_end_become_one_replacement_character() {
        let mut f = Filter::new(&[], None);
        assert_eq!(run(&mut f, &[&[b'a', 0xE2, 0x82]]).0, "a\u{FFFD}");
    }

    #[test]
    fn a_nul_byte_is_text() {
        let mut f = Filter::new(&[], None);
        assert_eq!(run(&mut f, &[b"a\0b"]).0, "a\0b");
    }

    #[test]
    fn a_stop_string_ends_the_text_before_it() {
        let mut f = Filter::new(&["###"], None);
        let (text, cut) = run(&mut f, &[b"one two ###three"]);
        assert_eq!((text.as_str(), cut), ("one two ", Some(Cut::StopString)));
    }

    #[test]
    fn a_stop_string_split_between_tokens_is_found() {
        let mut f = Filter::new(&["###"], None);
        let (text, cut) = run(&mut f, &[b"ab#", b"#", b"#cd"]);
        assert_eq!((text.as_str(), cut), ("ab", Some(Cut::StopString)));
    }

    #[test]
    fn the_start_of_a_stop_string_that_does_not_complete_is_released() {
        let mut f = Filter::new(&["###"], None);
        assert_eq!(run(&mut f, &[b"ab##", b"c"]).0, "ab##c");
    }

    #[test]
    fn text_is_held_back_only_as_far_as_a_stop_string_could_start() {
        let mut f = Filter::new(&["###"], None);
        // "###" is 3 bytes, so the last 2 bytes wait.
        assert_eq!(f.push(b"hello").text, "hel");
    }

    #[test]
    fn the_earliest_of_several_stop_strings_wins() {
        let mut f = Filter::new(&["b", "a"], None);
        assert_eq!(run(&mut f, &[b"xxabxx"]).0, "xx");
    }

    #[test]
    fn nothing_is_released_after_a_cut() {
        let mut f = Filter::new(&["x"], None);
        f.push(b"ax");
        assert_eq!(f.push(b"more"), Pushed::default());
    }

    #[test]
    fn a_stop_string_with_a_multibyte_character_is_held_back_on_a_boundary() {
        let mut f = Filter::new(&["é!"], None);
        // Holding back 2 bytes of "aé" would cut the "é" in half; the text released must stay valid.
        let out = f.push("aé".as_bytes());
        assert!(out.text == "a" || out.text.is_empty());
        let (rest, cut) = run(&mut f, &["!".as_bytes()]);
        assert_eq!(
            (format!("{}{rest}", out.text).as_str(), cut),
            ("a", Some(Cut::StopString))
        );
    }

    #[test]
    fn two_sentences_end_after_the_second_full_stop() {
        let mut f = Filter::new(&[], Some(2));
        let (text, cut) = run(&mut f, &[b"It checks orders. It also logs them. And more."]);
        assert_eq!(
            (text.as_str(), cut),
            (
                "It checks orders. It also logs them.",
                Some(Cut::SentenceLimit)
            )
        );
    }

    #[test]
    fn a_sentence_end_split_between_tokens_is_found() {
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(&mut f, &[b"It checks orders", b".", b" Then", b" more"]);
        assert_eq!(
            (text.as_str(), cut),
            ("It checks orders.", Some(Cut::SentenceLimit))
        );
    }

    #[test]
    fn a_full_stop_at_the_very_end_is_not_a_cut() {
        // Nothing follows, so the text just ends: the caller sees the end of the turn.
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(&mut f, &[b"It checks orders."]);
        assert_eq!((text.as_str(), cut), ("It checks orders.", None));
    }

    #[test]
    fn question_and_exclamation_marks_end_sentences() {
        let mut f = Filter::new(&[], Some(2));
        let (text, cut) = run(&mut f, &[b"Is it? Yes! Really"]);
        assert_eq!(
            (text.as_str(), cut),
            ("Is it? Yes!", Some(Cut::SentenceLimit))
        );
    }

    #[test]
    fn a_dot_inside_a_name_is_not_a_sentence_end() {
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(&mut f, &[b"Calls OrderService.Cancel and v1.2 here. Next"]);
        assert_eq!(
            (text.as_str(), cut),
            (
                "Calls OrderService.Cancel and v1.2 here.",
                Some(Cut::SentenceLimit)
            )
        );
    }

    #[test]
    fn abbreviations_are_not_sentence_ends() {
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(
            &mut f,
            &[b"Checks things, e.g. orders, i.e. carts, etc. and users. Next"],
        );
        assert_eq!(
            (text.as_str(), cut),
            (
                "Checks things, e.g. orders, i.e. carts, etc. and users.",
                Some(Cut::SentenceLimit)
            )
        );
    }

    #[test]
    fn a_list_number_is_not_a_sentence_end() {
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(&mut f, &[b"1. Validates input. 2. Saves"]);
        assert_eq!(
            (text.as_str(), cut),
            ("1. Validates input.", Some(Cut::SentenceLimit))
        );
    }

    #[test]
    fn a_closing_quote_after_the_full_stop_belongs_to_the_sentence() {
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(&mut f, &[b"It says \"no.\" Then"]);
        assert_eq!(
            (text.as_str(), cut),
            ("It says \"no.\"", Some(Cut::SentenceLimit))
        );
    }

    #[test]
    fn a_line_break_after_the_full_stop_ends_the_sentence() {
        let mut f = Filter::new(&[], Some(1));
        let (text, cut) = run(&mut f, &[b"Done.\nMore"]);
        assert_eq!((text.as_str(), cut), ("Done.", Some(Cut::SentenceLimit)));
    }

    #[test]
    fn a_stop_string_and_a_sentence_limit_work_together() {
        let mut f = Filter::new(&["END"], Some(3));
        let (text, cut) = run(&mut f, &[b"One. Two END Three. Four. "]);
        assert_eq!((text.as_str(), cut), ("One. Two ", Some(Cut::StopString)));
    }

    #[test]
    fn without_a_limit_sentences_are_not_counted() {
        let mut f = Filter::new(&[], None);
        assert_eq!(run(&mut f, &[b"A. B. C. D. E. F."]).0, "A. B. C. D. E. F.");
    }
}
