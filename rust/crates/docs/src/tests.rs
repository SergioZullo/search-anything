//! The Swift tests this crate ports (`OfficeTests`, `PortableDocsTests`, `RulesTests.htmlBecomesPlainText`), named after
//! them with the Swift expected strings verbatim, then the behaviours of `docs/DOCUMENTS-PORT.md` section 7, one test
//! for each limit, and damaged files.

use std::io::{Cursor, Read, Write};

use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::limits::Limits;
use crate::xml::Scanner;
use crate::{DocError, text, text_with};

// MARK: Fixtures

fn zip_of(parts: &[(&str, &str)], deflate: bool) -> Vec<u8> {
    let method = if deflate {
        CompressionMethod::Deflated
    } else {
        CompressionMethod::Stored
    };
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in parts {
        writer
            .start_file(
                *name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn lines(parts: &[&str]) -> String {
    parts.join("\n")
}

const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;

fn workbook() -> Vec<(&'static str, String)> {
    vec![
        (
            "_rels/.rels",
            lines(&[
                XML,
                concat!(
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" "#,
                    r#"Target="xl/workbook.xml"/></Relationships>"#
                ),
            ]),
        ),
        (
            "xl/workbook.xml",
            lines(&[
                XML,
                concat!(
                    r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" "#,
                    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>"#,
                    r#"<sheet name="Budget &amp; devis" sheetId="2" r:id="rId2"/><sheet name="Notes" sheetId="1" r:id="rId1"/>"#,
                    r#"</sheets></workbook>"#
                ),
            ]),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            lines(&[
                XML,
                concat!(
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" "#,
                    r#"Target="worksheets/sheet1.xml"/>"#,
                    r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" "#,
                    r#"Target="/xl/worksheets/sheet2.xml"/>"#,
                    r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" "#,
                    r#"Target="sharedStrings.xml"/></Relationships>"#
                ),
            ]),
        ),
        (
            "xl/sharedStrings.xml",
            lines(&[
                XML,
                concat!(
                    r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="3" uniqueCount="3">"#,
                    r#"<si><t>Toiture</t></si>"#,
                    r#"<si><r><t xml:space="preserve">Zinc </t></r><r><rPr><b/></rPr><t>quartz</t></r>"#,
                    r#"<rPh sb="0" eb="1"><t>ジンク</t></rPh></si>"#,
                    r#"<si><t>Menuiserie</t></si></sst>"#
                ),
            ]),
        ),
        (
            "xl/worksheets/sheet2.xml",
            lines(&[
                XML,
                concat!(
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
                    r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>12000</v></c><c r="C1" s="1"/></row>"#,
                    r#"<row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2" t="b"><v>1</v></c><c r="C2" t="e"><v>#N/A</v></c></row>"#,
                    r#"<row r="3"><c r="A3" t="inlineStr"><is><t>&#201;chafaudage</t></is></c>"#,
                    r#"<c r="B3" t="str"><f>IF(B1&gt;0,"OK","")</f><v>OK</v></c></row>"#,
                    r#"<row r="4"/></sheetData></worksheet>"#
                ),
            ]),
        ),
        (
            "xl/worksheets/sheet1.xml",
            lines(&[
                XML,
                concat!(
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
                    r#"<row r="1"><c r="A1" t="s"><v>2</v></c></row></sheetData></worksheet>"#
                ),
            ]),
        ),
    ]
}

fn deck() -> Vec<(&'static str, String)> {
    vec![
        (
            "_rels/.rels",
            lines(&[
                XML,
                concat!(
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" "#,
                    r#"Target="ppt/presentation.xml"/></Relationships>"#
                ),
            ]),
        ),
        (
            "ppt/presentation.xml",
            lines(&[
                XML,
                concat!(
                    r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" "#,
                    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                    r#"<p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>"#,
                    r#"<p:sldIdLst><p:sldId id="257" r:id="rId3"/><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#
                ),
            ]),
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            lines(&[
                XML,
                concat!(
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" "#,
                    r#"Target="slideMasters/slideMaster1.xml"/>"#,
                    r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" "#,
                    r#"Target="slides/slide1.xml"/>"#,
                    r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" "#,
                    r#"Target="slides/slide2.xml"/></Relationships>"#
                ),
            ]),
        ),
        (
            "ppt/slides/slide2.xml",
            lines(&[
                XML,
                concat!(
                    r#"<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
                    r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree>"#,
                    r#"<p:sp><p:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="fr-FR"/><a:t>Lancement du projet</a:t></a:r></a:p></p:txBody></p:sp>"#,
                    r#"<p:sp><p:txBody><a:p><a:r><a:t xml:space="preserve">Planning </a:t></a:r><a:r><a:t>T3</a:t></a:r></a:p>"#,
                    r#"<a:p><a:r><a:t>Budget</a:t></a:r><a:br/><a:r><a:t>validé</a:t></a:r></a:p>"#,
                    r#"<a:p><a:fld id="{B6F15528}" type="slidenum"><a:t>1</a:t></a:fld></a:p></p:txBody></p:sp>"#,
                    r#"</p:spTree></p:cSld></p:sld>"#
                ),
            ]),
        ),
        (
            "ppt/slides/_rels/slide2.xml.rels",
            lines(&[
                XML,
                concat!(
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" "#,
                    r#"Target="../slideLayouts/slideLayout1.xml"/>"#,
                    r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" "#,
                    r#"Target="../notesSlides/notesSlide1.xml"/></Relationships>"#
                ),
            ]),
        ),
        (
            "ppt/notesSlides/notesSlide1.xml",
            lines(&[
                XML,
                concat!(
                    r#"<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
                    r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree>"#,
                    r#"<p:sp><p:txBody><a:p><a:r><a:t>Rappeler le devis du couvreur</a:t></a:r></a:p></p:txBody></p:sp>"#,
                    r#"<p:sp><p:txBody><a:p><a:fld id="{1}" type="slidenum"><a:t>1</a:t></a:fld></a:p></p:txBody></p:sp>"#,
                    r#"</p:spTree></p:cSld></p:notes>"#
                ),
            ]),
        ),
        (
            "ppt/slides/slide1.xml",
            lines(&[
                XML,
                concat!(
                    r#"<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
                    r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree>"#,
                    r#"<p:sp><p:txBody><a:p><a:r><a:t>Annexe : contacts &lt;fournisseurs&gt;</a:t></a:r></a:p></p:txBody></p:sp>"#,
                    r#"</p:spTree></p:cSld></p:sld>"#
                ),
            ]),
        ),
    ]
}

fn calc() -> Vec<(&'static str, String)> {
    vec![
        (
            "mimetype",
            "application/vnd.oasis.opendocument.spreadsheet".to_owned(),
        ),
        (
            "content.xml",
            lines(&[
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                concat!(
                    r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" "#,
                    r#"xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" "#,
                    r#"xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
                    r#"<office:body><office:spreadsheet><table:table table:name="Inventaire">"#,
                    r#"<table:table-column table:number-columns-repeated="3"/>"#,
                    r#"<table:table-row><table:table-cell office:value-type="string"><text:p>Tuiles<text:s/>canal</text:p>"#,
                    r#"</table:table-cell><table:table-cell office:value-type="float" office:value="340"><text:p>340</text:p>"#,
                    r#"</table:table-cell><table:table-cell office:value-type="boolean" office:boolean-value="true"><text:p>VRAI</text:p>"#,
                    r#"</table:table-cell><table:table-cell table:number-columns-repeated="1021"/></table:table-row>"#,
                    r#"<table:table-row table:number-rows-repeated="1048574"><table:table-cell table:number-columns-repeated="1024"/>"#,
                    r#"</table:table-row>"#,
                    r#"<table:table-row><table:table-cell><office:annotation><dc:creator>Jean</dc:creator>"#,
                    r#"<dc:date>2024-01-01T00:00:00</dc:date><text:p>À recommander</text:p></office:annotation>"#,
                    r#"<text:p>Gouttières</text:p></table:table-cell></table:table-row>"#,
                    r#"</table:table></office:spreadsheet></office:body></office:document-content>"#
                ),
            ]),
        ),
    ]
}

fn impress() -> Vec<(&'static str, String)> {
    vec![
        (
            "mimetype",
            "application/vnd.oasis.opendocument.presentation".to_owned(),
        ),
        (
            "content.xml",
            lines(&[
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                concat!(
                    r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" "#,
                    r#"xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" "#,
                    r#"xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0" "#,
                    r#"xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:presentation>"#,
                    r#"<draw:page draw:name="page1"><draw:frame><draw:text-box>"#,
                    r#"<text:p>Bilan<text:tab/>2024</text:p>"#
                ),
                r#"<text:p><text:span>Chantier</text:span> terminé<text:line-break/>en avance</text:p>"#,
                concat!(
                    r#"</draw:text-box></draw:frame><presentation:notes><draw:page-thumbnail/><draw:frame><draw:text-box>"#,
                    r#"<text:p>Remercier l'équipe <text:page-number>1</text:page-number></text:p>"#
                ),
                concat!(
                    r#"</draw:text-box></draw:frame></presentation:notes></draw:page>"#,
                    r#"<draw:page draw:name="page2"><draw:frame><draw:text-box><text:h>Perspectives</text:h>"#,
                    r#"</draw:text-box></draw:frame></draw:page>"#,
                    r#"</office:presentation></office:body></office:document-content>"#
                ),
            ]),
        ),
    ]
}

fn zip_parts(parts: &[(&str, String)], deflate: bool) -> Vec<u8> {
    let borrowed: Vec<(&str, &str)> = parts
        .iter()
        .map(|(name, body)| (*name, body.as_str()))
        .collect();
    zip_of(&borrowed, deflate)
}

/// What `DocExtractor.text(of:)` makes of the file, or its error as Swift prints it.
fn read(extension: &str, data: &[u8]) -> Result<String, String> {
    text(extension, data).map_err(|e| e.to_string())
}

fn failure(extension: &str, data: &[u8]) -> Option<String> {
    read(extension, data).err()
}

/// An xlsx of the given sheets (name, sheet XML), the strings in a shared table.
fn xlsx(sheets: &[(&str, String)], shared: &[&str]) -> Vec<u8> {
    let kind = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let mut book = String::from(r#"<workbook xmlns:r="x"><sheets>"#);
    let mut rels = String::from("<Relationships>");
    for (at, (name, _)) in sheets.iter().enumerate() {
        book += &format!(r#"<sheet name="{name}" r:id="rId{}"/>"#, at + 1);
        rels += &format!(
            r#"<Relationship Id="rId{}" Type="{kind}/worksheet" Target="worksheets/s{}.xml"/>"#,
            at + 1,
            at + 1
        );
    }
    book += "</sheets></workbook>";
    rels += &format!(
        r#"<Relationship Id="rS" Type="{kind}/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#
    );
    let strings: String = shared
        .iter()
        .map(|s| format!("<si><t>{s}</t></si>"))
        .collect();
    let mut parts: Vec<(String, String)> = vec![
        ("xl/workbook.xml".to_owned(), book),
        ("xl/_rels/workbook.xml.rels".to_owned(), rels),
        (
            "xl/sharedStrings.xml".to_owned(),
            format!("<sst>{strings}</sst>"),
        ),
    ];
    for (at, (_, xml)) in sheets.iter().enumerate() {
        parts.push((format!("xl/worksheets/s{}.xml", at + 1), xml.clone()));
    }
    let borrowed: Vec<(&str, &str)> = parts
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_str()))
        .collect();
    zip_of(&borrowed, true)
}

fn inline_row(at: usize, text: &str) -> String {
    format!(r#"<row r="{at}"><c t="inlineStr"><is><t>{text}</t></is></c></row>"#)
}

fn sheet_of(rows: &str) -> String {
    format!("<worksheet><sheetData>{rows}</sheetData></worksheet>")
}

// MARK: OfficeTests

#[test]
fn spreadsheet_sheets_come_in_the_workbooks_order() {
    let data = zip_parts(&workbook(), false);
    let expected = lines(&[
        "Budget & devis",
        "Toiture\t12000",
        "Zinc quartz",
        "Échafaudage\tOK",
        "",
        "Notes",
        "Menuiserie",
    ]);
    assert_eq!(read("xlsx", &data), Ok(expected));
}

#[test]
fn presentation_slides_come_in_the_decks_order_with_their_notes() {
    let data = zip_parts(&deck(), false);
    let expected = lines(&[
        "Lancement du projet",
        "Planning T3",
        "Budget",
        "validé",
        "Rappeler le devis du couvreur",
        "",
        "Annexe : contacts <fournisseurs>",
    ]);
    assert_eq!(read("pptx", &data), Ok(expected));
}

#[test]
fn open_document_spreadsheet() {
    let data = zip_parts(&calc(), false);
    assert_eq!(
        read("ods", &data),
        Ok(lines(&[
            "Inventaire",
            "Tuiles canal\t340",
            "À recommander Gouttières"
        ]))
    );
}

#[test]
fn open_document_presentation() {
    let data = zip_parts(&impress(), false);
    let expected = lines(&[
        "Bilan 2024",
        "Chantier terminé",
        "en avance",
        "Remercier l'équipe",
        "",
        "Perspectives",
    ]);
    assert_eq!(read("odp", &data), Ok(expected));
}

/// Office deflates its parts.
#[test]
fn deflated_parts_are_read() {
    let data = zip_parts(&workbook(), true);
    assert!(
        read("xlsx", &data)
            .unwrap()
            .starts_with("Budget & devis\nToiture\t12000")
    );
}

#[test]
fn password_protected_file_is_reported_so() {
    let mut data = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    data.extend([0u8; 504]);
    assert_eq!(
        failure("xlsx", &data).as_deref(),
        Some("password-protected")
    );
}

#[test]
fn other_files_are_unreadable() {
    assert_eq!(
        failure("pptx", b"plain text").as_deref(),
        Some("unreadable: not a zip file")
    );
    let partless = zip_of(
        &[("mimetype", "application/vnd.oasis.opendocument.spreadsheet")],
        false,
    );
    assert_eq!(
        failure("ods", &partless).as_deref(),
        Some("unreadable: no content.xml inside")
    );
}

#[test]
fn relationship_targets_become_entry_names() {
    use crate::office::resolve;
    assert_eq!(
        resolve("../notesSlides/notesSlide1.xml", "ppt/slides"),
        "ppt/notesSlides/notesSlide1.xml"
    );
    assert_eq!(
        resolve("/xl/worksheets/sheet2.xml", "xl"),
        "xl/worksheets/sheet2.xml"
    );
    assert_eq!(resolve("xl/workbook.xml", ""), "xl/workbook.xml");
}

// MARK: PortableDocsTests

/// A zip of a few KB can declare an entry of any size, and extracting allocates the declared size whole.
#[test]
fn zip_entries_over_the_cap_are_refused_before_anything_is_allocated() {
    let small = zip_of(
        &[(
            "word/document.xml",
            "<w:document><w:p>hello there</w:p></w:document>",
        )],
        true,
    );
    assert!(read("docx", &small).unwrap().contains("hello there"));
    let declared = (Limits::DEFAULT.max_entry_bytes + 1) as usize;
    let body = "A".repeat(declared);
    let huge = zip_of(&[("word/document.xml", &body)], true);
    assert!(huge.len() < 1 << 20);
    assert_eq!(
        failure("docx", &huge).as_deref(),
        Some("unreadable: word/document.xml is 64 MB, more than is read")
    );
}

/// \\uN is a signed 16-bit value; anything past that used to trap the conversion and end the helper.
#[test]
fn rtf_unicode_values_out_of_range_are_dropped() {
    let rtf = text("rtf", b"{\\rtf1 a\\u99999999999?b\\u-99999?c\\u8364?d}").unwrap();
    assert!(rtf.contains('\u{20AC}'));
    assert!(rtf.starts_with('a') && rtf.ends_with('d'));
    assert_eq!(text("rtf", b"{\\rtf1 \\u4294967296?x}").unwrap(), "x");
}

// MARK: RulesTests

#[test]
fn html_becomes_plain_text() {
    let html = lines(&[
        "<html><head><title>T</title><style>p { color: red }</style></head>",
        "<body><h1>Trip &amp; plans</h1><p>Fly to <b>Tokyo</b>&nbsp;on Friday.</p><script>var x = 1;</script>",
        "<p>Caf&#233; &#x2014; ramen</p><!-- hidden --></body></html>",
    ]);
    assert_eq!(
        text("html", html.as_bytes()).unwrap(),
        "Trip & plans\nFly to Tokyo on Friday.\nCafé — ramen"
    );
    assert_eq!(
        text("htm", html.as_bytes()).unwrap(),
        "Trip & plans\nFly to Tokyo on Friday.\nCafé — ramen"
    );
}

// MARK: Section 7: bugs reproduced

#[test]
fn numeric_entities_are_decoded_after_named_ones() {
    assert_eq!(
        text("html", b"x &amp;#39; y &amp;#x41; z").unwrap(),
        "x ' y A z"
    );
}

#[test]
fn named_entity_order_is_fixed_with_amp_last() {
    // Swift's order is random; here `&amp;lt;` is always the text `&lt;`.
    assert_eq!(
        text("html", b"&amp;lt; &amp;amp; &amp;nbsp;").unwrap(),
        "&lt; &amp; &nbsp;"
    );
}

#[test]
fn html_quirks_of_the_original_stay() {
    // Tags go before entities, so escaped tags come back as text.
    assert_eq!(text("html", b"&lt;b&gt;").unwrap(), "<b>");
    // `&#X41;` (capital X) is not decoded.
    assert_eq!(text("html", b"&#X41; &#x41;").unwrap(), "&#X41; A");
    // A bare `<` swallows text up to the next `>`.
    assert_eq!(text("html", b"a < b and c > d").unwrap(), "a d");
    // An unclosed script is kept, its tag stripped.
    assert_eq!(text("html", b"<script>var x = 1;").unwrap(), "var x = 1;");
    // A value that is no scalar, or doesn't fit, is a space.
    assert_eq!(text("html", b"a&#xD800;b&#99999999999;c").unwrap(), "a b c");
}

#[test]
fn html_blank_lines_are_removed() {
    assert_eq!(
        text("html", b"<p>a</p>\n\n<p></p><p>b</p>").unwrap(),
        "a\nb"
    );
}

#[test]
fn html_tags_are_matched_in_any_case() {
    assert_eq!(
        text("html", b"<SCRIPT>x</SCRIPT >a<BR>b<STYLE>y</Style>").unwrap(),
        "a\nb"
    );
}

#[test]
fn icu_whitespace_leaves_vertical_tab_and_next_line_beside_a_newline() {
    // ICU's `\s` has no U+000B or U+0085, so `\s*\n\s*` doesn't take them; the final trim does.
    assert_eq!(text("html", "a\u{0B}\nb".as_bytes()).unwrap(), "a\u{0B}\nb");
    assert_eq!(text("html", "a\n\u{85}b".as_bytes()).unwrap(), "a\n\u{85}b");
    assert_eq!(
        text("html", "\u{0B}\u{85} a \u{85}\u{0B}".as_bytes()).unwrap(),
        "a"
    );
    // Other spaces, a no-break space among them, are `\p{Z}`.
    assert_eq!(
        text("html", "a\u{A0}\n\u{3000}b".as_bytes()).unwrap(),
        "a\nb"
    );
}

#[test]
fn html_is_read_through_its_byte_order_mark_or_as_latin_1() {
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend("<p>caf\u{e9}</p>".encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(text("html", &utf16).unwrap(), "café");
    assert_eq!(text("html", b"\xEF\xBB\xBF<p>ok</p>").unwrap(), "ok");
    assert_eq!(text("html", b"<p>caf\xE9</p>").unwrap(), "café");
}

#[test]
fn docx_reads_paragraphs_breaks_and_tabs() {
    let body = concat!(
        r#"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t>world</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>a &amp; b</w:t><w:br/><w:t>next</w:t></w:r></w:p><w:p/><w:p><w:r><w:t>last</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:tabs><w:tab w:val="left"/></w:tabs></w:pPr><w:r><w:t>x</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#
    );
    let data = zip_of(&[("word/document.xml", body)], true);
    // The empty paragraph's blank line goes (section 7, item 3); `<w:tabs>` is not `<w:tab>`, the tab inside it is.
    assert_eq!(
        read("docx", &data),
        Ok("Hello world\na & b\nnext\nlast\nx".to_owned())
    );
}

#[test]
fn odt_reads_headings_spaces_tabs_and_line_breaks() {
    let body = concat!(
        r#"<office:document-content><office:body><office:text><text:h>Title</text:h>"#,
        r#"<text:p>one<text:s text:c="3"/>two<text:tab/>three<text:line-break/>four</text:p><text:p></text:p>"#,
        r#"<text:p>end</text:p></office:text></office:body></office:document-content>"#
    );
    let data = zip_of(&[("content.xml", body)], false);
    assert_eq!(
        read("odt", &data),
        Ok("Title\none two three\nfour\nend".to_owned())
    );
}

#[test]
fn missing_word_parts_and_encrypted_docx_are_unreadable() {
    let data = zip_of(&[("other.xml", "x")], false);
    assert_eq!(
        failure("docx", &data).as_deref(),
        Some("unreadable: no word/document.xml inside")
    );
    assert_eq!(
        failure("odt", &data).as_deref(),
        Some("unreadable: no content.xml inside")
    );
    // The OLE signature means "password-protected" for the spreadsheet and presentation readers only (section 7, item 8).
    let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    ole.extend([0u8; 64]);
    assert_eq!(
        failure("docx", &ole).as_deref(),
        Some("unreadable: not a zip file")
    );
    for kind in ["pptx", "ods", "odp"] {
        assert_eq!(failure(kind, &ole).as_deref(), Some("password-protected"));
    }
}

#[test]
fn legacy_word_and_other_types_are_refused() {
    assert_eq!(
        failure("doc", b"x").as_deref(),
        Some("unreadable: legacy Word (.doc) files aren't read on this system")
    );
    assert_eq!(
        text("pdf", b"x"),
        Err(DocError::Unsupported("pdf".to_owned()))
    );
    assert!(read("XLSX", &zip_parts(&workbook(), false)).is_ok());
}

#[test]
fn rtf_reads_text_escapes_and_skips_destinations() {
    let rtf = concat!(
        r"{\rtf1\ansi\deff0{\fonttbl{\f0 Arial;}}{\colortbl;\red0;}{\*\generator Word;}{\info{\title No}}",
        r"Hello\par World\tab x\~y \'e9\'80\'81 \u233? \u-3913?\uc2\u65 zz\emdash \lquote q\rquote \\ \{ \} \line end}"
    );
    // By hand, as the Swift code reads it: `\u-3913` is 61623 (U+F0B7) and its `?` is skipped; `\uc2` makes `\u65` (A)
    // skip two characters, the `zz`; the space ending a control word is part of it, a literal one is text.
    let expected = "Hello\nWorld\tx y \u{e9}\u{20AC}\u{81} \u{e9} \u{F0B7}A\u{2014}\u{2018}q\u{2019}\\ { } \nend";
    assert_eq!(text("rtf", rtf.as_bytes()).unwrap(), expected);
}

#[test]
fn rtf_backslash_newline_is_a_line_break_and_raw_newlines_are_dropped() {
    assert_eq!(
        text("rtf", b"{\\rtf1 a\\\nb\r\nc\\\rd}").unwrap(),
        "a\nbc\nd"
    );
}

#[test]
fn rtf_sign_on_a_hex_escape_is_read_as_swift_reads_it() {
    // `UInt8("+f", radix: 16)` is 15 in Swift.
    assert_eq!(text("rtf", b"{\\rtf1 \\'+f}").unwrap(), "\u{f}");
    assert_eq!(text("rtf", b"{\\rtf1 \\'zz}").unwrap(), "zz");
}

#[test]
fn xml_entities_are_decoded_as_the_scanner_does() {
    let decode = |text: &str| {
        Scanner::new(text.as_bytes())
            .string(0..text.len(), false)
            .into_owned()
    };
    assert_eq!(
        decode("a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;"),
        "a & b <c> \"d\" 'e'"
    );
    assert_eq!(
        decode("&#233; &#xe9; &#XE9; &#x+41; &#+65;"),
        "\u{e9} \u{e9} \u{e9} A A"
    );
    // Unknown, unfinished and too-far entities stay as written; `&amp;lt;` is decoded once.
    assert_eq!(
        decode("&bogus; &amp &#; &#xZZ; &amp;lt;"),
        "&bogus; &amp &#; &#xZZ; &lt;"
    );
    assert_eq!(decode("&abcdefghijk;"), "&abcdefghijk;");
    assert_eq!(decode("&abcdefghij;"), "&abcdefghij;");
    assert_eq!(decode("&#1234567890;"), "&#1234567890;");
    // The `;` has to be within twelve characters counting the `&`: ten of entity name at most.
    assert_eq!(decode("&#0000000065;"), "&#0000000065;");
    assert_eq!(decode("&#000000065;"), "A");
}

#[test]
fn cdata_is_raw() {
    let cells = r#"<c t="inlineStr"><is><t><![CDATA[a &amp; b]]></t></is></c>"#;
    let data = xlsx(&[("S", sheet_of(&format!("<row>{cells}</row>")))], &[]);
    assert_eq!(read("xlsx", &data), Ok("S\na &amp; b".to_owned()));
}

#[test]
fn the_first_matching_relationship_in_the_file_is_the_one_used() {
    let rels = concat!(
        r#"<Relationships><Relationship Id="a" Type="x/officeDocument" Target="xl/first.xml"/>"#,
        r#"<Relationship Id="b" Type="x/officeDocument" Target="xl/second.xml"/>"#,
        r#"<Relationship Id="a" Type="x/officeDocument" Target="xl/third.xml"/></Relationships>"#
    );
    let data = zip_of(
        &[
            ("_rels/.rels", rels),
            ("xl/third.xml", "<workbook/>"),
            ("xl/second.xml", "<workbook/>"),
        ],
        false,
    );
    // An id listed twice keeps its first place and its last target, so `third.xml` is what the first match names.
    assert_eq!(read("xlsx", &data), Ok(String::new()));
    let data = zip_of(
        &[("_rels/.rels", rels), ("xl/second.xml", "<workbook/>")],
        false,
    );
    assert_eq!(
        failure("xlsx", &data).as_deref(),
        Some("unreadable: no xl/third.xml inside")
    );
}

#[test]
fn empty_sheet_names_emit_an_empty_line() {
    let data = xlsx(
        &[
            ("", sheet_of(&inline_row(1, "x"))),
            ("B", sheet_of(&inline_row(1, "y"))),
        ],
        &[],
    );
    // "\nx\n\nB\ny\n" before the trim: the first sheet's empty name is a line of its own.
    assert_eq!(read("xlsx", &data), Ok("x\n\nB\ny".to_owned()));
}

#[test]
fn shared_strings_out_of_range_and_negative_are_empty() {
    let row = r#"<row><c t="s"><v> 1 </v></c><c t="s"><v>7</v></c><c t="s"><v>-1</v></c><c t="s"><v>x</v></c></row>"#;
    let data = xlsx(&[("S", sheet_of(row))], &["zero", "one"]);
    assert_eq!(read("xlsx", &data), Ok("S\none".to_owned()));
}

// MARK: Limits

fn small() -> Limits {
    Limits {
        max_entry_bytes: 1000,
        max_total_inflated: 1 << 20,
        max_entries: 100,
        max_part_reads: 100,
        ..Limits::DEFAULT
    }
}

#[test]
fn an_entry_declared_over_the_cap_is_refused_with_swifts_words() {
    let data = zip_of(&[("content.xml", &"a".repeat(2 << 20))], true);
    let limits = Limits {
        max_entry_bytes: 1 << 20,
        ..small()
    };
    assert_eq!(
        text_with("ods", &data, limits).unwrap_err().to_string(),
        "unreadable: content.xml is 2 MB, more than is read"
    );
}

#[test]
fn a_header_that_lies_about_its_size_does_not_get_past_the_inflated_cap() {
    let data = zip_of(&[("content.xml", &"a".repeat(2 << 20))], true);
    let mut lying = data.clone();
    // The central directory's uncompressed size (offset 24 of its record) says 100 bytes.
    let at = lying
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
        .unwrap();
    lying[at + 24..at + 28].copy_from_slice(&100u32.to_le_bytes());
    let limits = Limits {
        max_entry_bytes: 1 << 20,
        ..small()
    };
    let error = text_with("ods", &lying, limits).unwrap_err().to_string();
    // The zip reader itself stops an entry that inflates past its header, and that is `can't read`, as miniz's failure
    // is. `Archive::data` reads through `take(cap + 1)` as well, for a reader that wouldn't.
    assert_eq!(error, "unreadable: can't read content.xml");
    assert!(text("ods", &lying).is_err());
}

#[test]
fn an_entry_that_inflates_to_other_than_its_declared_size_is_unreadable() {
    let data = zip_of(&[("content.xml", &"a".repeat(2000))], true);
    let mut lying = data.clone();
    let at = lying
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
        .unwrap();
    lying[at + 24..at + 28].copy_from_slice(&100u32.to_le_bytes());
    assert_eq!(
        text_with("ods", &lying, small()).unwrap_err().to_string(),
        "unreadable: can't read content.xml"
    );
}

#[test]
fn an_inflated_bomb_is_stopped_at_the_real_cap() {
    // 100 MiB of one byte deflates to about 100 KB. Its header is made to say 10 bytes.
    let data = zip_of(&[("content.xml", &"a".repeat(100 << 20))], true);
    assert!(data.len() < 1 << 20);
    let mut lying = data.clone();
    let at = lying
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
        .unwrap();
    lying[at + 24..at + 28].copy_from_slice(&10u32.to_le_bytes());
    let error = text("ods", &lying).unwrap_err().to_string();
    assert_eq!(error, "unreadable: can't read content.xml");
    // And honestly declared, it is refused before inflating.
    assert_eq!(
        text("ods", &data).unwrap_err().to_string(),
        "unreadable: content.xml is 100 MB, more than is read"
    );
}

#[test]
fn the_total_that_may_be_inflated_is_bounded() {
    // Two sheets naming the same 600 KB part: 1.2 MB inflated against a 1 MiB total.
    let big = sheet_of(&inline_row(1, &"w".repeat(600 << 10)));
    let kind = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
    let book = r#"<workbook xmlns:r="x"><sheets><sheet name="A" r:id="1"/><sheet name="B" r:id="1"/></sheets></workbook>"#;
    let rels = format!(
        r#"<Relationships><Relationship Id="1" Type="{kind}" Target="s.xml"/></Relationships>"#
    );
    let data = zip_of(
        &[
            ("xl/workbook.xml", book),
            ("xl/_rels/workbook.xml.rels", &rels),
            ("xl/s.xml", &big),
        ],
        true,
    );
    let limits = Limits {
        max_total_inflated: 1 << 20,
        max_entry_bytes: 1 << 20,
        ..small()
    };
    assert_eq!(
        text_with(
            "xlsx",
            &data,
            Limits {
                max_total_inflated: 2 << 20,
                max_entry_bytes: 1 << 20,
                ..small()
            }
        )
        .unwrap()
        .matches('w')
        .count(),
        1200 << 10
    );
    assert_eq!(
        text_with("xlsx", &data, limits).unwrap_err().to_string(),
        "unreadable: more than 1 MB inside"
    );
}

#[test]
fn the_number_of_zip_entries_is_bounded() {
    let names: Vec<String> = (0..20).map(|n| format!("p{n}.xml")).collect();
    let parts: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "x")).collect();
    let data = zip_of(&parts, false);
    let limits = Limits {
        max_entries: 10,
        ..small()
    };
    assert_eq!(
        text_with("odp", &data, limits).unwrap_err().to_string(),
        "unreadable: more than 10 parts inside"
    );
    assert!(
        text_with(
            "odp",
            &data,
            Limits {
                max_entries: 20,
                ..small()
            }
        )
        .unwrap_err()
        .to_string()
        .contains("no content.xml")
    );
}

#[test]
fn the_number_of_parts_read_and_listed_is_bounded() {
    let sheets: Vec<(String, String)> = (0..8)
        .map(|n| (format!("S{n}"), sheet_of(&inline_row(1, "x"))))
        .collect();
    let borrowed: Vec<(&str, String)> = sheets
        .iter()
        .map(|(n, x)| (n.as_str(), x.clone()))
        .collect();
    let data = xlsx(&borrowed, &[]);
    let limits = Limits {
        max_part_reads: 5,
        max_entry_bytes: 1 << 20,
        ..small()
    };
    let error = text_with("xlsx", &data, limits).unwrap_err().to_string();
    assert!(
        error.starts_with("unreadable: more than 5 parts"),
        "{error}"
    );
    assert!(
        text_with(
            "xlsx",
            &data,
            Limits {
                max_entry_bytes: 1 << 20,
                ..small()
            }
        )
        .is_ok()
    );
}

#[test]
fn the_text_stops_a_line_past_the_output_cap() {
    // "S\n" is 2 bytes and each row 11: the second row takes the text to 24, past 20, and the third is not added.
    let rows: String = (1..=5).map(|n| inline_row(n, "0123456789")).collect();
    let data = xlsx(&[("S", sheet_of(&rows))], &[]);
    let limits = Limits {
        max_output_bytes: 20,
        ..small()
    };
    assert_eq!(
        text_with("xlsx", &data, limits),
        Ok("S\n0123456789\n0123456789".to_owned())
    );
}

#[test]
fn the_real_output_cap_is_ten_million_bytes() {
    let cell = "x".repeat(1000);
    let rows: String = (1..=12_000).map(|n| inline_row(n, &cell)).collect();
    let data = xlsx(&[("S", sheet_of(&rows))], &[]);
    let got = text("xlsx", &data).unwrap();
    // 2 bytes for the sheet, then 1,001 a row until the text is 10,000,000 or more: 9,990 rows make 9,999,992, the
    // next makes 10,000,993; the final newline is trimmed.
    assert_eq!(got.len(), 10_000_992);
}

#[test]
fn a_row_stops_collecting_cells_at_the_row_cap() {
    let cells: String = (0..50).map(|_| r#"<c t="s"><v>0</v></c>"#).collect();
    let data = xlsx(
        &[("S", sheet_of(&format!("<row>{cells}</row>")))],
        &["y".repeat(1000).as_str()],
    );
    let limits = Limits {
        max_row_bytes: 3000,
        max_entry_bytes: 1 << 20,
        ..small()
    };
    let got = text_with("xlsx", &data, limits).unwrap();
    // Cells of 1,001 bytes each: after two the row is at 2,002, under 3,000, so a third goes in and the fourth doesn't.
    assert_eq!(got.matches('\t').count(), 2);
}

// MARK: Damaged files

#[test]
fn a_truncated_zip_is_an_error_at_every_length() {
    let data = zip_parts(&workbook(), true);
    for length in 0..data.len() {
        assert!(text("xlsx", &data[..length]).is_err(), "length {length}");
    }
}

#[test]
fn garbage_does_not_panic_in_any_reader() {
    let junk: Vec<u8> = (0..4096u32)
        .map(|n| (n.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    for kind in ["xlsx", "pptx", "ods", "odp", "docx", "odt"] {
        assert!(text(kind, &junk).is_err(), "{kind}");
    }
    for kind in ["rtf", "html", "htm"] {
        assert!(text(kind, &junk).is_ok(), "{kind}");
    }
}

#[test]
fn a_corrupted_entry_fails_its_checksum() {
    let body = "<w:document><w:p>checksum me</w:p></w:document>";
    let mut data = zip_of(&[("word/document.xml", body)], false);
    let at = data.windows(11).position(|w| w == b"checksum me").unwrap();
    data[at] = b'X';
    assert_eq!(
        failure("docx", &data).as_deref(),
        Some("unreadable: can't read word/document.xml")
    );
}

#[test]
fn an_encrypted_entry_is_unreadable() {
    let mut data = zip_of(&[("word/document.xml", "<w:p>x</w:p>")], false);
    // Bit 0 of the general purpose flag, in the local header (offset 6) and the central one (offset 8).
    data[6] |= 1;
    let at = data
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
        .unwrap();
    data[at + 8] |= 1;
    assert_eq!(
        failure("docx", &data).as_deref(),
        Some("unreadable: can't read word/document.xml")
    );
}

#[test]
fn deeply_nested_xml_is_read_without_recursion() {
    let depth = 2_000_000;
    let nested = format!("{}x{}", "<a>".repeat(depth), "</a>".repeat(depth));
    let sheet = zip_of(
        &[(
            "content.xml",
            &format!("<table:table table:name=\"T\">{nested}<text:p>deep</text:p></table:table>"),
        )],
        true,
    );
    assert_eq!(read("ods", &sheet), Ok("T\ndeep".to_owned()));
    let word = zip_of(
        &[("word/document.xml", &format!("{nested}<w:t>deep</w:t>"))],
        true,
    );
    assert_eq!(read("docx", &word), Ok("x deep".to_owned()));
    let deck = zip_of(
        &[(
            "content.xml",
            &format!("{}<text:p>deep</text:p>", "<draw:page>".repeat(depth)),
        )],
        true,
    );
    assert!(read("odp", &deck).unwrap().ends_with("deep"));
}

#[test]
fn xml_that_is_not_utf_8_gets_replacement_characters_not_an_error() {
    let mut body = b"<table:table table:name=\"T\"><text:p>caf".to_vec();
    body.extend([0xE9, 0xFF]);
    body.extend(b"</text:p></table:table>");
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            "content.xml",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    writer.write_all(&body).unwrap();
    let data = writer.finish().unwrap().into_inner();
    assert_eq!(read("ods", &data), Ok("T\ncaf\u{FFFD}\u{FFFD}".to_owned()));
}

#[test]
fn an_unterminated_rtf_group_and_deep_groups_are_read_without_recursion() {
    assert_eq!(text("rtf", b"{\\rtf1 {\\fonttbl {\\f0 abc").unwrap(), "");
    assert_eq!(text("rtf", b"{\\rtf1 keep {{{ more").unwrap(), "keep  more");
    assert_eq!(text("rtf", b"{\\rtf1 \\").unwrap(), "");
    let deep = format!(
        "{{\\rtf1 {}{} after",
        "{\\info ".repeat(3_000_000),
        "}".repeat(10)
    );
    assert_eq!(text("rtf", deep.as_bytes()).unwrap(), "");
    let skipped_then_text = format!(
        "{{\\rtf1 a{{\\*{}}}b}}",
        "{x".repeat(3_000_000) + &"}".repeat(3_000_000)
    );
    assert_eq!(text("rtf", skipped_then_text.as_bytes()).unwrap(), "ab");
}

#[test]
fn unterminated_markup_in_html_and_xml_does_not_panic() {
    assert_eq!(text("html", b"<p>a<").unwrap(), "a<");
    assert_eq!(text("html", b"<!-- never closed <p>b</p>").unwrap(), "b");
    for tail in [
        "<",
        "</",
        "<a",
        "<a b=\"",
        "<![CDATA[",
        "<!--",
        "<?",
        "<a/",
        "</a",
    ] {
        let body = format!("<table:table table:name=\"T\"><text:p>t</text:p>{tail}");
        let data = zip_of(&[("content.xml", &body)], false);
        assert_eq!(read("ods", &data), Ok("T\nt".to_owned()), "{tail}");
    }
}

#[test]
fn rtf_hex_bytes_follow_the_declared_code_page() {
    // Arabic, Windows-1256: C7 E1 D3 E1 C7 E5 (alef lam seen lam alef heh).
    let arabic = b"{\\rtf1\\ansi\\ansicpg1256 \\'c7\\'e1\\'d3\\'e1\\'c7\\'e5 ok}";
    assert_eq!(
        text("rtf", arabic).unwrap(),
        "\u{627}\u{644}\u{633}\u{644}\u{627}\u{647} ok"
    );
    // Cyrillic, Windows-1251: CF F0 E8 E2 E5 F2 is "Привет".
    let russian = b"{\\rtf1\\ansicpg1251\\deff0 \\'cf\\'f0\\'e8\\'e2\\'e5\\'f2}";
    assert_eq!(
        text("rtf", russian).unwrap(),
        "\u{41F}\u{440}\u{438}\u{432}\u{435}\u{442}"
    );
    // Multi-byte: Shift-JIS 93 FA 96 7B is "日本", two bytes each, decoded together.
    let japanese = b"{\\rtf1\\ansicpg932 \\'93\\'fa\\'96\\'7b}";
    assert_eq!(text("rtf", japanese).unwrap(), "\u{65E5}\u{672C}");
    // No declaration, 1252, or an unknown page: Windows-1252.
    assert_eq!(text("rtf", b"{\\rtf1 \\'e9}").unwrap(), "\u{e9}");
    assert_eq!(
        text("rtf", b"{\\rtf1\\ansicpg1252 \\'80}").unwrap(),
        "\u{20AC}"
    );
    assert_eq!(
        text("rtf", b"{\\rtf1\\ansicpg99999 \\'e9}").unwrap(),
        "\u{e9}"
    );
}

#[test]
fn rtf_font_charset_picks_the_code_page_and_ends_with_its_group() {
    // As Cocoa writes Arabic: the document says 1252 and the font says charset 178 (Windows-1256).
    let rtf = b"{\\rtf1\\ansi\\ansicpg1252{\\fonttbl\\f0\\fnil\\fcharset178 Geeza;\\f1\\fcharset0 Arial;}\\f0 \\'c7\\'e1 {\\f1 \\'e9}\\'c7}";
    assert_eq!(text("rtf", rtf).unwrap(), "\u{627}\u{644} \u{e9}\u{627}");
    let cyrillic = b"{\\rtf1{\\fonttbl{\\f2\\fcharset204 Arial;}}\\f2\\'cf\\'f0}";
    assert_eq!(text("rtf", cyrillic).unwrap(), "\u{41F}\u{440}");
}

// MARK: Audit: growth that a file could drive

use std::time::{Duration, Instant};

/// 4 MiB of spaces, and many stray closing tags that each trimmed it again before the fix: seconds in a debug build.
const SPACES: usize = 4 << 20;

fn within(seconds: u64, run: impl FnOnce()) {
    let start = Instant::now();
    run();
    assert!(
        start.elapsed() < Duration::from_secs(seconds),
        "took {:?}",
        start.elapsed()
    );
}

#[test]
fn stray_cell_closes_do_not_trim_a_big_value_again_each_time() {
    let sheet = format!(
        "<row><c><v>{}</v></c>{}</row>",
        " ".repeat(SPACES),
        "</c>".repeat(3000)
    );
    let data = xlsx(&[("S", sheet)], &[]);
    within(5, || assert_eq!(read("xlsx", &data), Ok("S".to_owned())));
}

#[test]
fn stray_cell_closes_after_a_shared_string_index_of_spaces_are_cheap() {
    let sheet = format!(
        r#"<row><c t="s"><v>{} 1</v></c>{}</row>"#,
        " ".repeat(SPACES),
        "</c>".repeat(3000)
    );
    let data = xlsx(&[("S", sheet)], &["zero", "one"]);
    // Each stray close writes the cell again, as in Swift: 3,001 cells.
    let expected = format!("S\n{}", ["one"; 3001].join("\t"));
    within(5, || assert_eq!(read("xlsx", &data), Ok(expected)));
}

#[test]
fn stray_paragraph_closes_do_not_trim_a_big_paragraph_again_each_time() {
    let body = format!(
        "<text:p>{}</text:p>{}<text:p>end</text:p>",
        " ".repeat(SPACES),
        "</text:p>".repeat(3000) + &"<text:p>".repeat(3000)
    );
    let data = zip_of(&[("content.xml", &body)], true);
    within(5, || assert_eq!(read("ods", &data), Ok("end".to_owned())));
}

#[test]
fn a_cell_of_spaces_that_many_cells_point_at_is_not_walked_for_each() {
    let cells = r#"<c t="s"><v>0</v></c>"#.repeat(3000);
    let sheet = format!("<row>{cells}<c t=\"s\"><v>1</v></c></row>");
    let data = xlsx(&[("S", sheet)], &[" ".repeat(SPACES).as_str(), "x"]);
    within(5, || assert_eq!(read("xlsx", &data), Ok("S\nx".to_owned())));
}

#[test]
fn stray_paragraph_closes_do_not_add_the_same_text_again() {
    // Swift adds it again for each; a megabyte paragraph and a flood of closes would be terabytes.
    let body = format!(
        r#"<table:table table:name="T"><table:table-row><table:table-cell><text:p>{}</text:p>{}</table:table-cell></table:table-row></table:table>"#,
        "ab".repeat(1000),
        "</text:p>".repeat(50)
    );
    let data = zip_of(&[("content.xml", &body)], true);
    assert_eq!(read("ods", &data), Ok(format!("T\n{}", "ab".repeat(1000))));
}

#[test]
fn ods_rows_stop_collecting_cells_at_the_row_cap() {
    let cell = format!(
        "<table:table-cell><text:p>{}</text:p></table:table-cell>",
        "y".repeat(1000)
    );
    let body = format!(
        r#"<table:table table:name="T"><table:table-row>{}{}</table:table-row></table:table>"#,
        cell,
        "</table:table-cell>".repeat(500)
    );
    let data = zip_of(&[("content.xml", &body)], true);
    let limits = Limits {
        max_row_bytes: 3000,
        max_entry_bytes: 1 << 20,
        ..small()
    };
    assert!(text_with("ods", &data, limits).unwrap().len() < 3 * 1002 + 10);
}

#[test]
fn a_closing_si_without_an_opening_one_adds_no_string() {
    // Swift: strings are a, a, a, b, so index 1 reads "a". Here a, b.
    let row = r#"<row><c t="s"><v>1</v></c></row>"#;
    let data = xlsx_raw_with(
        "<sst><si><t>a</t></si></si></si><si><t>b</t></si></sst>",
        row,
    );
    assert_eq!(read("xlsx", &data), Ok("S\nb".to_owned()));
}

#[test]
fn shared_strings_are_kept_trimmed_once() {
    let data = xlsx(
        &[("S", sheet_of(r#"<row><c t="s"><v>0</v></c></row>"#))],
        &["  padded \u{a0}"],
    );
    assert_eq!(read("xlsx", &data), Ok("S\npadded".to_owned()));
}

#[test]
fn the_shared_strings_table_is_bounded() {
    let flood = "<si/>".repeat(5000);
    let data = xlsx_raw_with(
        &format!("<sst>{flood}</sst>"),
        r#"<row><c t="s"><v>0</v></c></row>"#,
    );
    let limits = Limits {
        max_shared_cost: 100_000,
        max_entry_bytes: 1 << 20,
        ..small()
    };
    assert_eq!(
        text_with("xlsx", &data, limits).unwrap_err().to_string(),
        "unreadable: more than 100000 bytes of shared strings"
    );
    assert_eq!(read("xlsx", &data), Ok("S".to_owned()));
}

/// An xlsx with one sheet "S" and the given shared-strings and sheet XML.
fn xlsx_raw_with(shared: &str, rows: &str) -> Vec<u8> {
    let kind = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let rels = format!(
        r#"<Relationships><Relationship Id="r1" Type="{kind}/worksheet" Target="s.xml"/><Relationship Id="r2" Type="{kind}/sharedStrings" Target="ss.xml"/></Relationships>"#
    );
    zip_of(
        &[
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="x"><sheets><sheet name="S" r:id="r1"/></sheets></workbook>"#,
            ),
            ("xl/_rels/workbook.xml.rels", &rels),
            ("xl/ss.xml", shared),
            ("xl/s.xml", &sheet_of(rows)),
        ],
        true,
    )
}

#[test]
fn a_relationship_target_past_the_cap_names_no_part() {
    let kind = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let long = format!("{}.xml", "a".repeat(2000));
    let rels = format!(
        r#"<Relationships><Relationship Id="r1" Type="{kind}/worksheet" Target="{long}"/><Relationship Id="r2" Type="{kind}/worksheet" Target="ok.xml"/></Relationships>"#
    );
    let book = r#"<workbook xmlns:r="x"><sheets><sheet name="Long" r:id="r1"/><sheet name="Short" r:id="r2"/></sheets></workbook>"#;
    let sheet = sheet_of(&inline_row(1, "x"));
    let data = zip_of(
        &[
            ("xl/workbook.xml", book),
            ("xl/_rels/workbook.xml.rels", &rels),
            (&format!("xl/{long}"), &sheet),
            ("xl/ok.xml", &sheet),
        ],
        true,
    );
    assert_eq!(read("xlsx", &data), Ok("Short\nx".to_owned()));
    let roomy = Limits {
        max_target_bytes: 4096,
        ..Limits::DEFAULT
    };
    assert_eq!(
        text_with("xlsx", &data, roomy),
        Ok("Long\nx\n\nShort\nx".to_owned())
    );
}

#[test]
fn html_and_rtf_past_the_input_cap_are_refused() {
    let limits = Limits {
        max_text_input: 3 << 20,
        ..Limits::DEFAULT
    };
    let big = vec![b'a'; (3 << 20) + 1];
    for kind in ["html", "htm", "rtf"] {
        assert_eq!(
            text_with(kind, &big, limits).unwrap_err().to_string(),
            "unreadable: 3 MB, more than is read"
        );
        assert!(text_with(kind, &big[..3 << 20], limits).is_ok());
    }
}

#[test]
fn decks_of_more_than_ten_thousand_parts_open() {
    let names: Vec<String> = (0..12_000)
        .map(|n| format!("ppt/slides/slide{n}.xml"))
        .collect();
    let parts: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "<p:sld/>")).collect();
    let data = zip_of(&parts, false);
    assert_eq!(Limits::DEFAULT.max_entries, 65_535);
    // Opened (the archive is not refused for its size); it has no presentation part, so it says that.
    assert_eq!(
        failure("pptx", &data),
        Some("unreadable: no ppt/presentation.xml inside".to_owned())
    );
}

#[test]
fn a_reader_that_does_not_stop_at_the_declared_size_is_cut_at_the_cap() {
    // An endless reader and a header that says 100: only `take(cap + 1)` ends this. (The zip crate would refuse such an
    // entry itself, as `can't read`; this is the check that doesn't depend on it.)
    let cap = 5 << 20;
    let error =
        crate::zip::read_capped(std::io::repeat(b'x'), "content.xml", 100, cap).unwrap_err();
    assert_eq!(
        error.to_string(),
        "unreadable: content.xml is 5 MB, more than is read"
    );
    let exact =
        crate::zip::read_capped(std::io::repeat(b'x').take(cap), "content.xml", cap, cap).unwrap();
    assert_eq!(exact.len() as u64, cap);
}

// MARK: Reading through `Read + Seek`

/// A reader that counts the bytes it hands out.
struct Counting<R> {
    inner: R,
    read: std::rc::Rc<std::cell::Cell<u64>>,
}

impl<R: std::io::Read> std::io::Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

impl<R: std::io::Seek> std::io::Seek for Counting<R> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

#[test]
fn a_zip_is_read_from_a_reader_without_reading_the_parts_it_does_not_need() {
    // A presentation with 24 MiB of "media" that no reader looks at, stored.
    let mut parts = deck();
    let media = "m".repeat(24 << 20);
    parts.push(("ppt/media/image1.bin", media));
    let data = zip_parts(&parts, false);
    let expected = text("pptx", &data).unwrap();
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let reader = Counting {
        inner: Cursor::new(data.as_slice()),
        read: read.clone(),
    };
    let got = crate::text_from_reader("pptx", reader, data.len() as u64).unwrap();
    assert_eq!(got, expected);
    assert!(
        read.get() < 1 << 20,
        "read {} of {} bytes",
        read.get(),
        data.len()
    );
}

#[test]
fn every_type_reads_the_same_from_a_reader_as_from_bytes() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("xlsx", zip_parts(&workbook(), true)),
        ("pptx", zip_parts(&deck(), true)),
        ("ods", zip_parts(&calc(), false)),
        ("odp", zip_parts(&impress(), false)),
        ("html", b"<p>one &amp; two</p>".to_vec()),
        ("rtf", br"{\rtf1 Hello\par World}".to_vec()),
        (
            "docx",
            zip_of(&[("word/document.xml", "<w:p>x</w:p>")], true),
        ),
        (
            "odt",
            zip_of(&[("content.xml", "<text:p>x</text:p>")], false),
        ),
        ("xlsx", b"plain text".to_vec()),
    ];
    for (kind, data) in cases {
        let from_reader = crate::text_from_reader(kind, Cursor::new(&data), data.len() as u64);
        assert_eq!(from_reader, text(kind, &data), "{kind}");
    }
}

#[test]
fn a_password_protected_file_is_found_from_a_reader_too() {
    let mut data = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    data.extend([0u8; 504]);
    assert_eq!(
        crate::text_from_reader("xlsx", Cursor::new(&data), data.len() as u64),
        Err(DocError::Locked)
    );
}

#[test]
fn a_file_past_the_size_ceiling_is_refused_before_it_is_read() {
    let limits = Limits {
        max_file_bytes: 1000,
        ..Limits::DEFAULT
    };
    let data = vec![0u8; 3 << 20];
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let reader = Counting {
        inner: Cursor::new(data.as_slice()),
        read: read.clone(),
    };
    let error = crate::text_from("docx", reader, data.len() as u64, limits)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "unreadable: 3 MB, more than is read");
    assert_eq!(read.get(), 0);
}

#[test]
fn html_from_a_reader_stops_one_byte_past_its_cap_whatever_the_size_said() {
    let limits = Limits {
        max_text_input: 100,
        ..Limits::DEFAULT
    };
    let data = vec![b'a'; 5000];
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let reader = Counting {
        inner: Cursor::new(data.as_slice()),
        read: read.clone(),
    };
    // The caller said 10 bytes; the reader has 5,000.
    let error = crate::text_from("html", reader, 10, limits)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "unreadable: 0 MB, more than is read");
    assert!(read.get() <= 101 + 8192, "{}", read.get());
}

#[test]
fn the_largest_text_part_is_known_from_the_directory_and_pictures_do_not_count() {
    let big = "x".repeat(50_000);
    let data = zip_of(
        &[
            ("word/document.xml", "<w:document/>"),
            ("word/media/photo.bin", big.as_str()),
            ("word/_rels/document.xml.rels", "<Relationships/>"),
        ],
        false,
    );
    assert_eq!(
        crate::largest_part(std::io::Cursor::new(&data)),
        Some("<Relationships/>".len() as u64)
    );
    let data = zip_of(&[("word/document.xml", big.as_str())], true);
    assert_eq!(
        crate::largest_part(std::io::Cursor::new(&data)),
        Some(50_000)
    );
    // Not a zip: nothing is known, and the caller assumes the most.
    assert_eq!(crate::largest_part(std::io::Cursor::new(b"hello")), None);
}

/// Where the end record starts in a zip made by `zip_of` (it has no comment).
fn end_record(data: &[u8]) -> usize {
    data.len() - 22
}

fn part_of(data: &[u8]) -> Option<u64> {
    crate::largest_part(std::io::Cursor::new(data))
}

#[test]
fn a_directory_cut_short_or_lying_about_itself_is_not_estimated() {
    let data = zip_of(&[("word/document.xml", "<w:document/>")], false);
    assert_eq!(part_of(&data), Some(13));
    // The end of the file cut off: no end record.
    assert_eq!(part_of(&data[..data.len() - 5]), None);
    // More entries than the directory holds: the walk runs off its end.
    let mut more = data.clone();
    let at = end_record(&more);
    more[at + 10] = 3;
    more[at + 8] = 3;
    assert_eq!(part_of(&more), None);
    // A directory that starts past the end record.
    let mut past = data.clone();
    let at = end_record(&past);
    past[at + 16..at + 20].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
    assert_eq!(part_of(&past), None);
    // A directory entry that does not start with its signature.
    let mut sig = data.clone();
    let directory = u32::from_le_bytes(
        sig[end_record(&sig) + 16..end_record(&sig) + 20]
            .try_into()
            .unwrap(),
    );
    sig[directory as usize] = b'X';
    assert_eq!(part_of(&sig), None);
    // A name that says it is longer than the directory.
    let mut long = data.clone();
    let directory = directory as usize;
    long[directory + 28..directory + 30].copy_from_slice(&5000u16.to_le_bytes());
    assert_eq!(part_of(&long), None);
}

#[test]
fn a_zip64_directory_or_size_means_the_most_not_nothing() {
    let data = zip_of(&[("word/document.xml", "<w:document/>")], false);
    // A full count: the real one is in the zip64 record, which is not followed.
    let mut count = data.clone();
    let at = end_record(&count);
    count[at + 8..at + 12].copy_from_slice(&[0xFF; 4]);
    assert_eq!(part_of(&count), None);
    // A full size in an entry: bigger than a u32 can say.
    let mut size = data.clone();
    let directory = u32::from_le_bytes(size[at + 16..at + 20].try_into().unwrap()) as usize;
    size[directory + 24..directory + 28].copy_from_slice(&[0xFF; 4]);
    assert_eq!(part_of(&size), Some(u64::MAX));
}

/// A zip whose end record is real and whose last bytes are a second, fake end record inside its comment (what the zip
/// crate passes over, and then reads the real directory).
fn with_fake_end_record(entries: u32, name_len: usize, full_count: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..entries {
        let name = format!("{i:08x}").repeat(name_len / 8 + 1);
        let name = &name.as_bytes()[..name_len];
        out.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        let mut rest = [0u8; 42];
        rest[24..26].copy_from_slice(&u16::try_from(name_len).unwrap().to_le_bytes());
        out.extend_from_slice(&rest);
        out.extend_from_slice(name);
    }
    let size = u32::try_from(out.len()).unwrap();
    let mut fake = vec![0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0, 1, 0, 1, 0];
    fake.extend_from_slice(&46u32.to_le_bytes());
    fake.extend_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
    fake.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0]);
    let count = if full_count {
        0xFFFF
    } else {
        u16::try_from(entries).unwrap()
    };
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&u16::try_from(fake.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&fake);
    out
}

#[test]
fn a_directory_hidden_behind_a_fake_end_record_is_read_as_the_real_one_or_not_estimated() {
    // The zip64 shape of the first hostile file: the real record is full, the fake one after it says one entry.
    assert_eq!(part_of(&with_fake_end_record(2000, 8, true)), None);
    // The same without zip64: the fake record is passed over and the real directory is walked (no part is text).
    assert_eq!(part_of(&with_fake_end_record(2000, 8, false)), Some(0));
    // Long names are walked past, not read whole: 20 KB each.
    assert_eq!(part_of(&with_fake_end_record(300, 20_000, false)), Some(0));
}
