#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report
mod common;

use std::path::Path;

use common::{Content, Scratch, build, build_astral, build_with, prose, reader};
use pdf::{PdfError, Request, *};

fn read_all(path: &Path, request: &Request) -> (Outcome, Vec<Page>) {
    let mut pages = Vec::new();
    let outcome = reader()
        .read_pages(path, request, |page| pages.push(page))
        .expect("reads");
    (outcome, pages)
}

fn no_ocr(range: std::ops::Range<usize>) -> Request {
    Request {
        ocr: false,
        ..Request::new(range)
    }
}

#[test]
fn a_page_with_enough_text_is_a_text_page_and_a_short_one_is_an_image() {
    if !common::available() {
        return;
    }
    let long = prose(300);
    let long: Vec<&str> = long.iter().map(String::as_str).collect();
    let file = Scratch::new(
        "two.pdf",
        &build(
            &[Content::Lines(&long), Content::Lines(&["Just a caption"])],
            None,
        ),
    );
    let (outcome, pages) = read_all(&file.0, &no_ocr(0..2));
    assert_eq!(outcome.total, 2);
    assert_eq!(pages.len(), 2);
    assert!(pages[0].image.is_none() && pages[0].text.starts_with("The harbour lights"));
    assert_eq!(pages[0].number, 1);
    assert!(pages[1].image.is_some());
    assert_eq!(pages[1].text, "Just a caption");
    assert_eq!(pages[1].number, 2);
}

#[test]
fn a_rendered_page_is_rgb_at_the_asked_size_with_the_aspect_kept() {
    if !common::available() {
        return;
    }
    let file = Scratch::new(
        "shape.pdf",
        &build(&[Content::Lines(&["Hello there"])], None),
    );
    let (_, pages) = read_all(&file.0, &no_ocr(0..1));
    let image = pages[0].image.as_ref().expect("short page is an image");
    assert_eq!((image.width(), image.height()), (1082, 1400)); // 612 x 792 fitted into 1400: 612 * 1400 / 792
    assert_eq!(image.rgb().len(), 1082 * 1400 * 3);
}

#[test]
fn a_rendered_page_has_a_white_background_and_dark_text() {
    if !common::available() {
        return;
    }
    let file = Scratch::new(
        "ink.pdf",
        &build(&[Content::Lines(&["Hello there"]), Content::Empty], None),
    );
    let (_, pages) = read_all(&file.0, &no_ocr(0..2));
    let with_text = pages[0].image.as_ref().expect("image");
    let empty = pages[1].image.as_ref().expect("image");
    assert!(
        empty.rgb().iter().all(|&b| b == 255),
        "an empty page is all white"
    );
    assert!(
        with_text.rgb().iter().any(|&b| b < 64),
        "text is drawn dark"
    );
    assert_eq!(
        with_text.rgb()[0..3],
        [255, 255, 255],
        "the corner is paper"
    );
}

#[test]
fn colours_come_out_in_rgb_order_and_the_page_is_not_flipped() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("red.pdf", &build(&[Content::RedSquare], None));
    let image = reader().render_page(&file.0, 1, 792).expect("renders"); // 1 point = 1 pixel
    let pixel =
        |x: usize, y: usize| image.rgb()[(y * image.width() as usize + x) * 3..][..3].to_vec();
    assert_eq!(
        pixel(50, 792 - 50),
        [255, 0, 0],
        "the square is bottom left, and red"
    );
    assert_eq!(pixel(50, 50), [255, 255, 255], "the top left is paper");
}

#[test]
fn the_arabic_size_renders_at_2000_pixels() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("big.pdf", &build(&[Content::Lines(&["Hello"])], None));
    let image = reader().render_page(&file.0, 1, 2000).expect("renders");
    assert_eq!((image.width(), image.height()), (1545, 2000));
}

#[test]
fn render_page_counts_from_one_and_refuses_a_page_that_is_not_there() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("one.pdf", &build(&[Content::Lines(&["Hello"])], None));
    assert!(
        matches!(reader().render_page(&file.0, 0, 100), Err(PdfError::Unreadable(why)) if why == "no page 0")
    );
    assert!(
        matches!(reader().render_page(&file.0, 2, 100), Err(PdfError::Unreadable(why)) if why == "no page 2")
    );
}

#[test]
fn line_breaks_in_the_text_layer_become_newlines() {
    if !common::available() {
        return;
    }
    let file = Scratch::new(
        "lines.pdf",
        &build(&[Content::Lines(&["first line", "second line"])], None),
    );
    let (_, pages) = read_all(&file.0, &no_ocr(0..1));
    assert_eq!(pages[0].text, "first line\nsecond line");
}

#[test]
fn the_title_comes_from_info() {
    if !common::available() {
        return;
    }
    let file = Scratch::new(
        "title.pdf",
        &build(&[Content::Empty], Some("/Title (Quarterly notes)")),
    );
    let (outcome, _) = read_all(&file.0, &no_ocr(0..1));
    assert_eq!(outcome.title.as_deref(), Some("Quarterly notes"));
}

// PDFMetadataTests.swift: an Info key with an invalid name escape must not stop the page being read.
#[test]
fn an_invalid_info_key_does_not_stop_extraction() {
    if !common::available() {
        return;
    }
    let info = "/Title (Quarterly notes) /Bad#FF (ignored metadata)";
    let file = Scratch::new(
        "badkey.pdf",
        &build(
            &[Content::Lines(&[
                "Find this sentence in the extracted page.",
            ])],
            Some(info),
        ),
    );
    let (outcome, pages) = read_all(
        &file.0,
        &Request {
            min_text: 1,
            ..no_ocr(0..1)
        },
    );
    assert_eq!(outcome.total, 1);
    assert_eq!(outcome.title.as_deref(), Some("Quarterly notes"));
    assert_eq!(pages.len(), 1);
    assert!(pages[0].text.contains("Find this sentence"));
}

#[test]
fn a_utf16_title_is_decoded() {
    if !common::available() {
        return;
    }
    // FE FF, then "Étude" in UTF-16BE
    let file = Scratch::new(
        "utf16.pdf",
        &build(
            &[Content::Empty],
            Some("/Title <FEFF00C9007400750064006500>"),
        ),
    );
    let (outcome, _) = read_all(&file.0, &no_ocr(0..1));
    assert_eq!(outcome.title.as_deref(), Some("\u{C9}tude"));
}

#[test]
fn no_title_and_an_empty_title_are_both_none() {
    if !common::available() {
        return;
    }
    // `pdfium-render` answers the same for all three (see `library::title`): P's rule, the file name is used.
    let without = Scratch::new(
        "notitle.pdf",
        &build(&[Content::Empty], Some("/Author (Someone)")),
    );
    let empty = Scratch::new(
        "emptytitle.pdf",
        &build(&[Content::Empty], Some("/Title ()")),
    );
    let bare = Scratch::new("noinfo.pdf", &build(&[Content::Empty], None));
    for file in [&without, &empty, &bare] {
        assert_eq!(read_all(&file.0, &no_ocr(0..1)).0.title, None);
    }
}

#[test]
fn a_password_protected_pdf_is_locked() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("locked.pdf", &common::build_locked());
    let error = reader()
        .read_pages(&file.0, &no_ocr(0..1), |_| {})
        .expect_err("locked");
    assert!(matches!(error, PdfError::Locked), "{error:?}");
    assert_eq!(error.to_string(), "password-protected");
}

#[test]
fn damaged_input_is_an_error_and_never_a_panic() {
    if !common::available() {
        return;
    }
    let good = build(&[Content::Lines(&["Hello"])], None);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        (
            "garbage",
            (0..4096u32).map(|i| (i * 31 % 251) as u8).collect(),
        ),
        ("text", b"this is not a pdf at all".to_vec()),
        ("header only", b"%PDF-1.4\n".to_vec()),
        ("cut inside the first object", good[..30].to_vec()),
        ("zeros", vec![0; 10_000]),
    ];
    for (name, bytes) in cases {
        let file = Scratch::new(name, &bytes);
        let result = reader().read_pages(&file.0, &no_ocr(0..5), |_| {});
        assert!(
            matches!(&result, Err(PdfError::Unreadable(why)) if why == "can't open PDF"),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn a_file_cut_before_its_trailer_is_read_as_far_as_pdfium_can_rebuild_it() {
    if !common::available() {
        return;
    }
    // PDFium rebuilds a missing cross-reference table by scanning; that is PDFium's repair, not a failure to accept.
    let good = build(&[Content::Lines(&["Hello"])], None);
    let file = Scratch::new("cut.pdf", &good[..good.len() / 2]);
    match reader().read_pages(&file.0, &no_ocr(0..5), |_| {}) {
        Ok(outcome) => assert!(outcome.total <= 1),
        Err(error) => assert_eq!(error.to_string(), "unreadable: can't open PDF"),
    }
}

#[test]
fn input_that_cannot_open_gives_cant_open_pdf() {
    if !common::available() {
        return;
    }
    for (name, bytes) in [
        ("garbage", b"garbage garbage".to_vec()),
        ("empty", Vec::new()),
        ("header", b"%PDF-1.4\n".to_vec()),
    ] {
        let file = Scratch::new(name, &bytes);
        let error = reader()
            .read_pages(&file.0, &no_ocr(0..1), |_| {})
            .expect_err(name);
        assert_eq!(error.to_string(), "unreadable: can't open PDF", "{name}");
    }
}

#[test]
fn a_missing_file_and_a_folder_are_errors() {
    if !common::available() {
        return;
    }
    let missing = Path::new("/nonexistent/folder/none.pdf");
    assert!(matches!(
        reader().read_pages(missing, &no_ocr(0..1), |_| {}),
        Err(PdfError::Unreadable(_))
    ));
    assert!(
        reader()
            .read_pages(&std::env::temp_dir(), &no_ocr(0..1), |_| {})
            .is_err()
    );
}

#[test]
fn more_pages_than_the_limit_is_refused_before_anything_is_read() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("limit.pdf", &build(&[Content::Empty], None));
    let error = reader()
        .read_pages(&file.0, &no_ocr(0..MAX_PAGES_PER_CALL + 1), |_| {
            panic!("read")
        })
        .expect_err("refused");
    assert!(matches!(error, PdfError::TooManyPages { asked } if asked == MAX_PAGES_PER_CALL + 1));
}

#[test]
fn a_render_size_over_the_limit_is_refused() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("size.pdf", &build(&[Content::Empty], None));
    for pixels in [0, MAX_RENDER_PIXELS + 1] {
        let request = Request {
            render_pixels: pixels,
            ..no_ocr(0..1)
        };
        assert!(matches!(
            reader().read_pages(&file.0, &request, |_| {}),
            Err(PdfError::BadRenderSize { .. })
        ));
        assert!(matches!(
            reader().render_page(&file.0, 1, pixels),
            Err(PdfError::BadRenderSize { .. })
        ));
    }
}

#[test]
fn a_page_past_the_end_reads_nothing() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("past.pdf", &build(&[Content::Empty, Content::Empty], None));
    let (outcome, pages) = read_all(&file.0, &no_ocr(5..10));
    assert_eq!((outcome.total, pages.len()), (2, 0));
}

#[test]
fn a_step_reads_only_its_pages_and_numbers_them_from_one() {
    if !common::available() {
        return;
    }
    let pages: Vec<Content<'_>> = (0..5).map(|_| Content::Lines(&["x"])).collect();
    let file = Scratch::new("step.pdf", &build(&pages, None));
    let (outcome, got) = read_all(&file.0, &no_ocr(2..4));
    assert_eq!(outcome.total, 5);
    assert_eq!(got.iter().map(|p| p.number).collect::<Vec<_>>(), vec![3, 4]);
}

#[test]
fn a_page_with_a_million_bytes_of_text_is_cut_and_says_so() {
    if !common::available() {
        return;
    }
    // Off the page to the right, which `PdfPageText::all()` would not have returned at all.
    let file = Scratch::new(
        "huge.pdf",
        &build(&[Content::OffPage(MAX_PAGE_TEXT_BYTES + 5000)], None),
    );
    let (_, pages) = read_all(&file.0, &no_ocr(0..1));
    assert!(pages[0].truncated);
    assert_eq!(pages[0].text.len(), MAX_PAGE_TEXT_BYTES);
    assert!(pages[0].image.is_none());
}

#[test]
fn text_off_the_page_is_still_read() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("off.pdf", &build(&[Content::OffPage(500)], None));
    let (_, pages) = read_all(&file.0, &no_ocr(0..1));
    assert_eq!(pages[0].text.len(), 500);
}

#[test]
fn two_threads_take_turns_with_the_one_library() {
    if !common::available() {
        return;
    }
    let long = prose(300);
    let long: Vec<&str> = long.iter().map(String::as_str).collect();
    let file = Scratch::new("threads.pdf", &build(&[Content::Lines(&long)], None));
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| read_all(&file.0, &no_ocr(0..1)).1.len()))
            .collect();
        for handle in handles {
            assert_eq!(handle.join().expect("no panic"), 1);
        }
    });
}

#[cfg(target_os = "macos")]
#[test]
fn vision_reads_the_words_of_a_rendered_page() {
    if !common::available() {
        return;
    }
    let file = Scratch::new(
        "ocr.pdf",
        &build(
            &[Content::Lines(&[
                "Invoice number K7Q2LM",
                "Total due 1,284.50",
            ])],
            None,
        ),
    );
    let image = reader()
        .render_page(&file.0, 1, RENDER_PIXELS)
        .expect("renders");
    let read = ocr_text(&image).expect("Vision reads");
    assert!(read.contains("K7Q2LM"), "{read:?}");
    assert!(read.contains("1,284.50"), "{read:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_blank_page_reads_as_no_words() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("blank.pdf", &build(&[Content::Empty], None));
    let image = reader().render_page(&file.0, 1, 600).expect("renders");
    assert_eq!(ocr_text(&image).expect("Vision reads"), "");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn without_vision_ocr_is_absent() {
    if !common::available() {
        return;
    }
    assert!(!ocr_available());
}

#[test]
fn a_hyphen_at_a_line_end_is_kept_with_its_line_break_as_pdfkit_has_it() {
    if !common::available() {
        return;
    }
    let lines = ["We practised man-", "overboard drills with the crew."];
    let file = Scratch::new("hyphen.pdf", &build(&[Content::Lines(&lines)], None));
    let (_, pages) = read_all(&file.0, &no_ocr(0..1));
    assert_eq!(
        pages[0].text,
        "We practised man-\noverboard drills with the crew."
    );
}

#[test]
fn a_character_outside_the_bmp_is_one_character_not_two_replacements() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("astral.pdf", &build_astral());
    let (_, pages) = read_all(&file.0, &no_ocr(0..1));
    assert!(pages[0].text.contains('\u{1F600}'), "{:?}", pages[0].text);
    assert!(!pages[0].text.contains('\u{FFFD}'), "{:?}", pages[0].text);
}

#[test]
fn the_whole_media_box_is_rendered_not_the_crop_box() {
    if !common::available() {
        return;
    }
    // Swift's Mac path renders `.mediaBox`; PDFium alone would give the 50 x 20 point crop box.
    let bytes = build_with(
        &[Content::Lines(&["Hello"])],
        None,
        "/CropBox [100 100 150 120]",
    );
    let file = Scratch::new("cropbox.pdf", &bytes);
    let image = reader().render_page(&file.0, 1, 1400).expect("renders");
    assert_eq!((image.width(), image.height()), (1082, 1400));
}

#[test]
fn a_rotated_page_is_rendered_turned() {
    if !common::available() {
        return;
    }
    let bytes = build_with(&[Content::Lines(&["Hello"])], None, "/Rotate 90");
    let file = Scratch::new("rotate.pdf", &bytes);
    let image = reader().render_page(&file.0, 1, 1400).expect("renders");
    assert_eq!((image.width(), image.height()), (1400, 1082));
}

#[test]
fn a_panic_in_the_callers_closure_is_the_callers_and_the_library_stays_usable() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("visitor.pdf", &build(&[Content::Lines(&["Hello"])], None));
    let caught = std::panic::catch_unwind(|| {
        let _ = reader().read_pages(&file.0, &no_ocr(0..1), |_| panic!("caller bug"));
    });
    let payload = caught.expect_err("the panic propagates");
    assert_eq!(payload.downcast_ref::<&str>(), Some(&"caller bug"));
    assert_eq!(read_all(&file.0, &no_ocr(0..1)).1.len(), 1);
}

#[test]
fn a_very_long_title_is_cut_at_the_limit() {
    if !common::available() {
        return;
    }
    let info = format!("/Title ({})", "t".repeat(MAX_TITLE_BYTES * 5));
    let file = Scratch::new("longtitle.pdf", &build(&[Content::Empty], Some(&info)));
    let title = read_all(&file.0, &no_ocr(0..1)).0.title.expect("a title");
    assert_eq!(title.len(), MAX_TITLE_BYTES);
}

#[test]
fn pages_past_the_page_cap_are_not_read() {
    if !common::available() {
        return;
    }
    let file = Scratch::new("cap.pdf", &build(&[Content::Empty], None));
    let (outcome, pages) = read_all(&file.0, &no_ocr(MAX_PAGES..MAX_PAGES + 10));
    assert_eq!((outcome.total, pages.len()), (1, 0));
}

#[test]
fn a_file_that_is_already_open_is_read_from_its_start_whatever_its_offset() {
    if !common::available() {
        return;
    }
    use std::io::{Seek, SeekFrom};
    let file = Scratch::new(
        "open.pdf",
        &build(&[Content::Lines(&["The open file speaks"])], None),
    );
    let mut open = std::fs::File::open(&file.0).expect("opens");
    // Where a worker finds a file that another process (the one that started it) has already read from.
    open.seek(SeekFrom::End(0)).expect("seeks");
    let mut texts = Vec::new();
    reader()
        .read_pages_of(open, &no_ocr(0..1), |page| texts.push(page.text))
        .expect("reads");
    assert_eq!(texts, vec!["The open file speaks".to_string()]);
}
