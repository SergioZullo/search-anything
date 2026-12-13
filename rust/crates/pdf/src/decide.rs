//! The per-page decision (spec 2.5, path A with Vision; without it, path P): text page, or a page read as an image.

use unicode_segmentation::UnicodeSegmentation;

use crate::limits::{ARABIC_RENDER_PIXELS, MAX_PAGE_TEXT_BYTES};
use crate::problem::{PageTextProblem, has_arabic};
use crate::types::Bitmap;

/// Text recognition on a rendered page. Only Apple Vision implements it; tests use a fake.
pub(crate) trait Recognizer {
    /// Accurate recognition reads Arabic here (macOS 15 and later).
    fn reads_arabic(&self) -> bool;
    fn recognize(&self, image: &Bitmap) -> Result<String, String>;
}

/// What `decide` made of one page, before the caller adds the page number and timing.
#[derive(Debug)]
pub(crate) struct Decision {
    pub text: String,
    pub image: Option<Bitmap>,
    pub ocr: bool,
    pub garbled: Option<String>,
    pub truncated: bool,
    pub ocr_failed: bool,
}

/// Swift's `Character` count.
pub(crate) fn graphemes(text: &str) -> usize {
    text.graphemes(true).count()
}

/// P's cleaning of the layer text: `\r\n` and `\r` become `\n`, then trimmed (PDF+Portable.swift:48, 98). Trimming is
/// Swift's `.whitespacesAndNewlines`, which is Unicode White_Space like Rust's.
pub(crate) fn clean(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

/// Cuts at a character boundary at or below `MAX_PAGE_TEXT_BYTES`.
fn cap(mut text: String, truncated: &mut bool) -> String {
    if text.len() > MAX_PAGE_TEXT_BYTES {
        let mut end = MAX_PAGE_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        *truncated = true;
    }
    text
}

/// `render(px)` draws the page at `px` on the long side, or `None` when it cannot. Returns `None` when the page is
/// dropped (a render that failed, even with some text: Swift 7.5).
pub(crate) fn decide(
    layer: &str,
    layer_truncated: bool,
    min_text: usize,
    render_pixels: u32,
    render: &mut dyn FnMut(u32) -> Option<Bitmap>,
    ocr: Option<&dyn Recognizer>,
) -> Option<Decision> {
    let mut truncated = layer_truncated;
    let mut ocr_failed = false;
    let mut text = cap(clean(layer), &mut truncated);
    let mut garbled: Option<String> = None;
    let text_page = |text: String, ocr: bool, truncated: bool| {
        Some(Decision {
            text,
            image: None,
            ocr,
            garbled: None,
            truncated,
            ocr_failed: false,
        })
    };
    match PageTextProblem::check(&text) {
        Some(PageTextProblem::LostLetters) => {
            // OCR's reading replaces the text layer only when it is real Arabic; otherwise the layer stays as it is.
            if let Some(engine) = ocr.filter(|engine| engine.reads_arabic())
                && let Some(image) = render(ARABIC_RENDER_PIXELS)
            {
                match engine.recognize(&image) {
                    Ok(read) => {
                        let read = clean(&read);
                        if graphemes(&read) >= min_text
                            && PageTextProblem::check(&read).is_none()
                            && has_arabic(&read)
                        {
                            // The reading replaces the layer, so the layer's cut no longer applies.
                            truncated = false;
                            let read = cap(read, &mut truncated);
                            return text_page(read, true, truncated);
                        }
                    }
                    Err(_) => ocr_failed = true,
                }
            }
            if graphemes(&text) >= min_text {
                return text_page(text, false, truncated);
            }
        }
        Some(PageTextProblem::GlyphOrder) => garbled = Some(std::mem::take(&mut text)),
        None => {
            if graphemes(&text) >= min_text {
                return text_page(text, false, truncated);
            }
        }
    }
    let image = render(render_pixels)?;
    let mut was_ocr = false;
    // A scan, or a page that is mostly a picture: its words come from OCR, for keyword search only. Not for a text
    // layer that came out in glyph order (Bengali), which OCR can't read either.
    if garbled.is_none()
        && let Some(engine) = ocr
    {
        match engine.recognize(&image) {
            Ok(read) => {
                let read = clean(&read);
                if graphemes(&read) > graphemes(&text) {
                    truncated = false;
                    text = cap(read, &mut truncated);
                    was_ocr = true;
                }
            }
            Err(_) => ocr_failed = true,
        }
    }
    Some(Decision {
        text,
        image: Some(image),
        ocr: was_ocr,
        garbled,
        truncated,
        ocr_failed,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    struct Fake {
        arabic: bool,
        says: RefCell<Vec<Result<String, String>>>,
        calls: Cell<usize>,
    }

    impl Fake {
        fn new(arabic: bool, says: Vec<Result<String, String>>) -> Self {
            Fake {
                arabic,
                says: RefCell::new(says),
                calls: Cell::new(0),
            }
        }
    }

    impl Recognizer for Fake {
        fn reads_arabic(&self) -> bool {
            self.arabic
        }
        fn recognize(&self, _: &Bitmap) -> Result<String, String> {
            self.calls.set(self.calls.get() + 1);
            let mut says = self.says.borrow_mut();
            if says.is_empty() {
                Ok(String::new())
            } else {
                says.remove(0)
            }
        }
    }

    fn bitmap(side: u32) -> Bitmap {
        let side = side.min(4);
        Bitmap::new(side, side, vec![255; (side * side * 3) as usize]).unwrap()
    }

    /// Records the sizes asked for.
    fn renderer(sizes: &RefCell<Vec<u32>>, works: bool) -> impl FnMut(u32) -> Option<Bitmap> + '_ {
        move |px| {
            sizes.borrow_mut().push(px);
            works.then(|| bitmap(px))
        }
    }

    const LOST: &str = "ارتفعت ا.بيعات بنسبة خمسة عشر با.ئة في الربع الثالث. زرنا مدينة البتراء ا?ثرية في جنوب ا?ردن.";
    const GLYPH_ORDER: &str =
        "বািড় ভাড়ার চিপ ধানমি ৭ নর রােডর িতন বডরেমর াট মািসক ২৫,০০০ টাকা ভাড়ায় দওয়া হেলা। ভাড়ায়া দুই মােসর";

    fn long(n: usize) -> String {
        "word ".repeat(n)
    }

    #[test]
    fn enough_text_is_a_text_page_and_nothing_is_rendered() {
        let sizes = RefCell::new(vec![]);
        let got = decide(
            &long(60),
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            None,
        )
        .unwrap();
        assert!(got.image.is_none() && !got.ocr && got.garbled.is_none());
        assert!(sizes.borrow().is_empty());
    }

    #[test]
    fn short_text_with_ocr_longer_than_the_layer_uses_the_ocr() {
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(
            false,
            vec![Ok("  scanned words here\r\nsecond line  ".into())],
        );
        let got = decide(
            "tiny",
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert!(got.ocr && got.image.is_some());
        assert_eq!(got.text, "scanned words here\nsecond line");
        assert_eq!(*sizes.borrow(), vec![1400]);
    }

    #[test]
    fn short_text_with_ocr_shorter_than_the_layer_keeps_the_layer() {
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(false, vec![Ok("x".into())]);
        let got = decide(
            "a short layer",
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert!(!got.ocr && got.image.is_some());
        assert_eq!(got.text, "a short layer");
    }

    #[test]
    fn without_ocr_a_short_page_is_an_image_with_its_layer_text() {
        let sizes = RefCell::new(vec![]);
        let got = decide(
            "a short layer",
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            None,
        )
        .unwrap();
        assert!(!got.ocr && got.image.is_some());
        assert_eq!(got.text, "a short layer");
    }

    #[test]
    fn glyph_order_becomes_an_image_with_the_layer_kept_aside_and_no_ocr() {
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(false, vec![Ok("should not be asked".into())]);
        let got = decide(
            GLYPH_ORDER,
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert_eq!(got.text, "");
        assert_eq!(got.garbled.as_deref(), Some(GLYPH_ORDER));
        assert!(got.image.is_some() && !got.ocr);
        assert_eq!(fake.calls.get(), 0);
    }

    #[test]
    fn lost_letters_are_replaced_by_arabic_ocr_of_a_2000_pixel_render() {
        let sizes = RefCell::new(vec![]);
        let read = "ارتفعت المبيعات بنسبة خمسة عشر بالمئة في الربع الثالث. ".repeat(6);
        let fake = Fake::new(true, vec![Ok(read.clone())]);
        let got = decide(
            LOST,
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert!(got.ocr && got.image.is_none());
        assert_eq!(got.text, read.trim());
        assert_eq!(*sizes.borrow(), vec![2000]);
    }

    #[test]
    fn lost_letters_ocr_without_arabic_is_not_accepted_and_a_long_layer_stays() {
        let sizes = RefCell::new(vec![]);
        let layer = format!("{LOST} {}", LOST.repeat(3));
        let fake = Fake::new(true, vec![Ok(long(60))]);
        let got = decide(
            &layer,
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert!(!got.ocr && got.image.is_none());
        assert_eq!(got.text, layer.trim());
    }

    #[test]
    fn lost_letters_that_cannot_be_improved_are_read_twice_when_short() {
        // Swift 7.6: the 2000 px read fails to be accepted, then the 1400 px read runs again.
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(true, vec![Ok("no".into()), Ok("no".into())]);
        let got = decide(
            LOST,
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert_eq!(fake.calls.get(), 2);
        assert_eq!(*sizes.borrow(), vec![2000, 1400]);
        assert!(got.image.is_some());
    }

    #[test]
    fn lost_letters_without_arabic_ocr_follow_the_plain_rules() {
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(false, vec![]);
        let got = decide(
            LOST,
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert_eq!(*sizes.borrow(), vec![1400]);
        assert!(got.image.is_some());
    }

    #[test]
    fn a_page_that_will_not_render_is_dropped_even_with_some_text() {
        let sizes = RefCell::new(vec![]);
        assert!(
            decide(
                "some text",
                false,
                200,
                1400,
                &mut renderer(&sizes, false),
                None
            )
            .is_none()
        );
    }

    #[test]
    fn an_ocr_failure_is_reported_and_leaves_the_layer() {
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(false, vec![Err("boom".into())]);
        let got = decide(
            "layer",
            false,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert!(got.ocr_failed && !got.ocr);
        assert_eq!(got.text, "layer");
    }

    #[test]
    fn line_breaks_are_unified_and_the_text_trimmed() {
        assert_eq!(clean("\r\n one\r two\n\r\n"), "one\n two");
    }

    #[test]
    fn the_threshold_counts_graphemes_not_bytes() {
        // 200 flags are 200 graphemes (400 scalars, 1600 bytes) and are enough; 199 are not.
        let sizes = RefCell::new(vec![]);
        let enough = "\u{1F1EF}\u{1F1F5}".repeat(200);
        assert!(
            decide(&enough, false, 200, 1400, &mut renderer(&sizes, true), None)
                .unwrap()
                .image
                .is_none()
        );
        let short = "\u{1F1EF}\u{1F1F5}".repeat(199);
        assert!(
            decide(&short, false, 200, 1400, &mut renderer(&sizes, true), None)
                .unwrap()
                .image
                .is_some()
        );
    }

    #[test]
    fn huge_text_is_cut_at_a_character_boundary_and_flagged() {
        let sizes = RefCell::new(vec![]);
        let huge = "é".repeat(MAX_PAGE_TEXT_BYTES);
        let got = decide(&huge, false, 200, 1400, &mut renderer(&sizes, true), None).unwrap();
        assert!(got.truncated);
        assert!(got.text.len() <= MAX_PAGE_TEXT_BYTES);
        assert!(got.text.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_cut_layer_replaced_by_ocr_is_no_longer_cut() {
        let sizes = RefCell::new(vec![]);
        let fake = Fake::new(
            false,
            vec![Ok("ocr words that are longer than the layer".into())],
        );
        let got = decide(
            "tiny",
            true,
            200,
            1400,
            &mut renderer(&sizes, true),
            Some(&fake),
        )
        .unwrap();
        assert!(got.ocr && !got.truncated);
    }

    #[test]
    fn a_cut_layer_that_stays_is_still_flagged_cut() {
        let sizes = RefCell::new(vec![]);
        let got = decide(
            &long(60),
            true,
            200,
            1400,
            &mut renderer(&sizes, true),
            None,
        )
        .unwrap();
        assert!(got.truncated);
    }
}
