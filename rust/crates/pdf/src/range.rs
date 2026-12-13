//! Which pages a call reads: the pure part of Swift's `Indexer` (first pass) and `finishLongFiles` (later steps).
//! Pages are 0-based here, as in Swift; `Page::number` is 1-based.

use std::ops::Range;

/// A PDF of up to this many pages is read whole in the first pass (Model.swift `bigPDFPages`).
pub const BIG_PDF_PAGES: usize = 50;
/// Later steps, and the first pass of a longer PDF, read this many pages (`pdfStep`).
pub const PDF_STEP: usize = 30;
/// A file's pages past this are left out (`maxPages`).
pub const MAX_PAGES: usize = 5_000;

/// Swift's `Range.clamped(to:)`: an empty result sits at the nearest end of `bounds`, never outside it.
pub fn clamped(range: Range<usize>, bounds: Range<usize>) -> Range<usize> {
    let lower = if bounds.start > range.start {
        bounds.start
    } else if bounds.end < range.start {
        bounds.end
    } else {
        range.start
    };
    let upper = if bounds.end < range.end {
        bounds.end
    } else if bounds.start > range.end {
        bounds.start
    } else {
        range.end
    };
    lower..upper
}

/// The pages to read: the step the job names, or for a first pass the first `PDF_STEP` pages of a long PDF and all
/// of a short one, kept inside `0..min(total, MAX_PAGES)` (Indexer.swift:433-438).
pub fn pages_to_read(step: Option<Range<usize>>, total: usize) -> Range<usize> {
    let wanted = step.unwrap_or(if total > BIG_PDF_PAGES {
        0..PDF_STEP
    } else {
        0..MAX_PAGES
    });
    clamped(wanted, 0..total.min(MAX_PAGES))
}

/// The steps that finish a long PDF (`finishLongFiles`, Indexer.swift:178-213). `read_to` is where the file's info says
/// it stopped, `last_place` the highest page stored (1-based, so also the next 0-based page), `read_end` where the
/// first pass meant to end. Each step is `start..min(start + PDF_STEP, end)`; the end is at least one past the start,
/// which settles a file whose length was only guessed.
pub fn later_steps(
    read_to: Option<usize>,
    last_place: Option<usize>,
    read_end: Option<usize>,
) -> Vec<Range<usize>> {
    // Past `MAX_PAGES` nothing is read (Indexer.swift:436 clamps the pages to it), whatever the stored numbers say.
    let mut start = read_to.or(last_place).unwrap_or(0).min(MAX_PAGES);
    let end = read_end
        .unwrap_or(0)
        .max(start.saturating_add(1))
        .min(MAX_PAGES);
    let mut steps = Vec::new();
    while start < end {
        steps.push(start..start.saturating_add(PDF_STEP).min(end));
        start = start.saturating_add(PDF_STEP);
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_pdf_is_read_whole_in_the_first_pass() {
        assert_eq!(pages_to_read(None, 3), 0..3);
        assert_eq!(pages_to_read(None, BIG_PDF_PAGES), 0..50);
    }

    #[test]
    fn a_long_pdf_gets_its_first_step_in_the_first_pass() {
        assert_eq!(pages_to_read(None, 51), 0..30);
        assert_eq!(pages_to_read(None, 120), 0..30);
    }

    #[test]
    fn a_step_is_kept_inside_the_pages_and_the_cap() {
        assert_eq!(pages_to_read(Some(90..120), 100), 90..100);
        assert_eq!(pages_to_read(Some(4990..5020), 9000), 4990..5000);
    }

    #[test]
    fn a_step_past_the_end_is_empty_at_the_end() {
        assert_eq!(pages_to_read(Some(130..160), 120), 120..120);
        assert_eq!(pages_to_read(None, 0), 0..0);
    }

    #[test]
    fn clamping_matches_swifts_range_clamped_to() {
        assert_eq!(clamped(40..50, 0..30), 30..30);
        assert_eq!(clamped(0..10, 5..30), 5..10);
        assert_eq!(clamped(0..4, 5..30), 5..5);
    }

    #[test]
    fn later_steps_go_on_from_where_the_file_stopped() {
        assert_eq!(
            later_steps(Some(30), None, Some(100)),
            vec![30..60, 60..90, 90..100]
        );
        assert_eq!(later_steps(None, Some(30), Some(60)), vec![30..60]);
        assert_eq!(later_steps(None, None, Some(45)), vec![0..30, 30..45]);
    }

    #[test]
    fn later_steps_stop_at_the_page_cap_and_never_overflow() {
        assert_eq!(later_steps(Some(4990), None, Some(9000)), vec![4990..5000]);
        assert!(later_steps(Some(5000), None, None).is_empty());
        assert!(later_steps(Some(usize::MAX), None, Some(usize::MAX)).is_empty());
        assert_eq!(later_steps(Some(0), None, Some(usize::MAX)).len(), 167);
    }

    #[test]
    fn later_steps_always_make_one_step() {
        assert_eq!(later_steps(Some(10), None, None), vec![10..11]);
        assert_eq!(later_steps(None, None, None), vec![0..1]);
    }
}
