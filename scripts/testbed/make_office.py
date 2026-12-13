#!/usr/bin/env python3
"""Writes Office and web documents with known content, for the types the other generators don't make: xlsx, pptx, ods
and odp as minimal zips written here (zipfile only; enough for DigUp's reader, not a full Office package), an html page
written by hand, and odt, doc, docx and rtf converted from html by macOS's textutil (lists and a table, which Cocoa lays
out its own way). A few files are broken on purpose, to record the errors the reader gives.

    python3 -I scripts/testbed/make_office.py <out_dir>        e.g. .dev/doc-oracle/testbed/synthetic/office

The zips have fixed timestamps, so they come out the same on every run; textutil's files may not.
"""
import os
import subprocess
import sys
import tempfile
import zipfile

STAMP = (2026, 1, 1, 0, 0, 0)
XML = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PKG = "http://schemas.openxmlformats.org/package/2006/relationships"


def write_zip(path, parts, deflate=True):
    """parts: (name, text) in order. ODF's mimetype goes first and stored, as the format asks."""
    with zipfile.ZipFile(path, "w") as z:
        for name, text in parts:
            info = zipfile.ZipInfo(name, date_time=STAMP)
            info.compress_type = zipfile.ZIP_STORED if (name == "mimetype" or not deflate) else zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            z.writestr(info, text.encode("utf-8"))


def rels(*items):
    body = "".join(f'<Relationship Id="{i}" Type="{t}" Target="{target}"/>' for i, t, target in items)
    return XML + f'<Relationships xmlns="{PKG}">{body}</Relationships>'


# MARK: xlsx

def xlsx(path):
    types = XML + (
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Override PartName="/xl/workbook.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
        '<Override PartName="/xl/worksheets/sheet1.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        '<Override PartName="/xl/worksheets/sheet2.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        '<Override PartName="/xl/sharedStrings.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>'
        '</Types>')
    workbook = XML + (
        '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
        f'xmlns:r="{REL}"><sheets>'
        # The second relationship comes first: sheets are read in this order, not the files'.
        '<sheet name="Expenses &amp; travel" sheetId="2" r:id="rId2"/>'
        '<sheet name="Field notes" sheetId="1" r:id="rId1"/>'
        '</sheets></workbook>')
    workbook_rels = rels(
        ("rId1", f"{REL}/worksheet", "worksheets/sheet1.xml"),
        ("rId2", f"{REL}/worksheet", "/xl/worksheets/sheet2.xml"),
        ("rId3", f"{REL}/sharedStrings", "sharedStrings.xml"))
    shared = XML + (
        '<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="5" uniqueCount="5">'
        '<si><t>Train tickets to the coast</t></si>'
        '<si><r><t xml:space="preserve">Rain </t></r><r><rPr><b/></rPr><t>jackets</t></r>'
        '<rPh sb="0" eb="1"><t>レイン</t></rPh></si>'
        '<si><t>Observed a pair of oystercatchers feeding on the mudflats at low tide near the harbour wall.</t></si>'
        '<si/>'
        '<si><t>Seal colony counted from the cliff path: forty-two adults and six pups resting on the rocks.</t></si>'
        '</sst>')
    expenses = XML + (
        '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>'
        '<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>86.5</v></c><c r="C1" s="1"/></row>'
        '<row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2" t="b"><v>1</v></c><c r="C2" t="e"><v>#DIV/0!</v></c></row>'
        '<row r="3"><c r="A3" t="inlineStr"><is><t>Caf&#233; on the pier</t></is></c>'
        '<c r="B3" t="str"><f>IF(B1&gt;50,"over","under")</f><v>over</v></c></row>'
        '<row r="4"><c r="A4" t="s"><v>3</v></c><c r="B4"><v>  </v></c></row>'
        '<row r="5"/></sheetData></worksheet>')
    notes = XML + (
        '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>'
        '<row r="1"><c r="A1" t="inlineStr"><is><t>Date</t></is></c><c r="B1" t="inlineStr"><is><t>Note</t></is></c></row>'
        '<row r="2"><c r="A2"><v>46023</v></c><c r="B2" t="s"><v>2</v></c></row>'
        '<row r="3"><c r="A3"><v>46024</v></c><c r="B3" t="s"><v>4</v></c></row>'
        '<row r="4"><c r="A4"><v>46025</v></c><c r="B4" t="s"><v>99</v></c></row>'
        '</sheetData></worksheet>')
    write_zip(path, [
        ("[Content_Types].xml", types),
        ("_rels/.rels", rels(("rId1", f"{REL}/officeDocument", "xl/workbook.xml"))),
        ("xl/workbook.xml", workbook),
        ("xl/_rels/workbook.xml.rels", workbook_rels),
        ("xl/sharedStrings.xml", shared),
        ("xl/worksheets/sheet1.xml", notes),
        ("xl/worksheets/sheet2.xml", expenses),
    ])


# MARK: pptx

def slide(paragraphs):
    return XML + (
        '<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
        'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree>'
        + "".join(f"<p:sp><p:txBody><a:bodyPr/>{p}</p:txBody></p:sp>" for p in paragraphs)
        + "</p:spTree></p:cSld></p:sld>")


def pptx(path):
    types = XML + (
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Override PartName="/ppt/presentation.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>'
        '<Override PartName="/ppt/slides/slide1.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>'
        '<Override PartName="/ppt/slides/slide2.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>'
        '<Override PartName="/ppt/notesSlides/notesSlide1.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml"/>'
        '</Types>')
    presentation = XML + (
        '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" '
        f'xmlns:r="{REL}">'
        '<p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>'
        '<p:sldIdLst><p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst></p:presentation>')
    presentation_rels = rels(
        ("rId1", f"{REL}/slideMaster", "slideMasters/slideMaster1.xml"),
        ("rId2", f"{REL}/slide", "slides/slide1.xml"),
        ("rId3", f"{REL}/slide", "slides/slide2.xml"))
    first = slide([
        '<a:p><a:r><a:rPr lang="en-GB"/><a:t>Launching the solar lantern</a:t></a:r></a:p>',
        '<a:p><a:r><a:t xml:space="preserve">Ships in </a:t></a:r><a:r><a:t>March</a:t></a:r></a:p>'
        '<a:p><a:r><a:t>Charges in six hours of sunlight</a:t></a:r><a:br/>'
        '<a:r><a:t>and lights a tent for three nights</a:t></a:r></a:p>'
        '<a:p><a:fld id="{B6F15528-0000}" type="slidenum"><a:t>1</a:t></a:fld></a:p>'
        '<a:p><a:r><a:t>   </a:t></a:r></a:p>',
    ])
    first_rels = rels(
        ("rId1", f"{REL}/slideLayout", "../slideLayouts/slideLayout1.xml"),
        ("rId2", f"{REL}/notesSlide", "../notesSlides/notesSlide1.xml"))
    notes = XML + (
        '<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
        'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree>'
        '<p:sp><p:txBody><a:p><a:r><a:t>Mention the pre-order discount for hiking clubs</a:t></a:r></a:p></p:txBody></p:sp>'
        '<p:sp><p:txBody><a:p><a:fld id="{1}" type="slidenum"><a:t>1</a:t></a:fld></a:p></p:txBody></p:sp>'
        '</p:spTree></p:cSld></p:notes>')
    second = slide([
        '<a:p><a:r><a:t>Appendix: suppliers &lt;draft&gt; &amp; costs</a:t></a:r></a:p>',
    ])
    write_zip(path, [
        ("[Content_Types].xml", types),
        ("_rels/.rels", rels(("rId1", f"{REL}/officeDocument", "ppt/presentation.xml"))),
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", presentation_rels),
        ("ppt/slides/slide1.xml", second),
        ("ppt/slides/slide2.xml", first),
        ("ppt/slides/_rels/slide2.xml.rels", first_rels),
        ("ppt/notesSlides/notesSlide1.xml", notes),
    ])


def empty_pptx(path):
    """A deck with no slides: the reader returns no text."""
    presentation = XML + (
        '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" '
        f'xmlns:r="{REL}"><p:sldIdLst/></p:presentation>')
    write_zip(path, [
        ("_rels/.rels", rels(("rId1", f"{REL}/officeDocument", "ppt/presentation.xml"))),
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", rels()),
    ])


# MARK: OpenDocument

ODF_NS = ('xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" '
          'xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" '
          'xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" '
          'xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" '
          'xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0" '
          'xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.3"')


def manifest(mime):
    return XML + (
        '<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.3">'
        f'<manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/>'
        '<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>'
        '</manifest:manifest>')


def ods(path):
    mime = "application/vnd.oasis.opendocument.spreadsheet"
    content = XML + (
        f'<office:document-content {ODF_NS}><office:body><office:spreadsheet>'
        '<table:table table:name="Seed packets">'
        '<table:table-column table:number-columns-repeated="3"/>'
        '<table:table-row><table:table-cell office:value-type="string"><text:p>Variety</text:p></table:table-cell>'
        '<table:table-cell office:value-type="string"><text:p>Packets</text:p></table:table-cell>'
        '<table:table-cell office:value-type="string"><text:p>Sown</text:p></table:table-cell></table:table-row>'
        '<table:table-row><table:table-cell office:value-type="string"><text:p>Runner<text:s/>beans</text:p>'
        '</table:table-cell><table:table-cell office:value-type="float" office:value="4"><text:p>4</text:p>'
        '</table:table-cell><table:table-cell office:value-type="boolean" office:boolean-value="true"><text:p>TRUE</text:p>'
        '</table:table-cell><table:table-cell table:number-columns-repeated="1021"/></table:table-row>'
        '<table:table-row><table:table-cell office:value-type="string" table:number-columns-repeated="2">'
        '<text:p>Rocket</text:p></table:table-cell>'
        '<table:covered-table-cell><text:p>merged</text:p></table:covered-table-cell></table:table-row>'
        '<table:table-row table:number-rows-repeated="1048570"><table:table-cell table:number-columns-repeated="1024"/>'
        '</table:table-row>'
        '<table:table-row><table:table-cell><office:annotation><dc:creator>Ana</dc:creator>'
        '<dc:date>2026-03-01T00:00:00</dc:date><text:p>Order more for the allotment</text:p></office:annotation>'
        '<text:p>Sweet<text:tab/>peas</text:p><text:p>climbing<text:line-break/>variety</text:p>'
        '</table:table-cell></table:table-row>'
        '</table:table>'
        '<table:table table:name="Planting diary">'
        '<table:table-row><table:table-cell office:value-type="string">'
        '<text:p>Sowed the tomatoes indoors on the windowsill and watered the seed trays with warm rainwater.</text:p>'
        '</table:table-cell></table:table-row>'
        '</table:table>'
        '</office:spreadsheet></office:body></office:document-content>')
    write_zip(path, [("mimetype", mime), ("META-INF/manifest.xml", manifest(mime)), ("content.xml", content)])


def odp(path):
    mime = "application/vnd.oasis.opendocument.presentation"
    content = XML + (
        f'<office:document-content {ODF_NS}><office:body><office:presentation>'
        '<draw:page draw:name="page1"><draw:frame><draw:text-box>'
        '<text:h>Library renovation</text:h>'
        '<text:p>Reading room<text:tab/>reopens in May</text:p>'
        '<text:p><text:span>New shelves</text:span> for the children&apos;s corner<text:line-break/>and a quiet study area</text:p>'
        '<text:p><text:date>01/03/2026</text:date></text:p>'
        '</draw:text-box></draw:frame>'
        '<presentation:notes><draw:page-thumbnail/><draw:frame><draw:text-box>'
        '<text:p>Thank the volunteers <text:page-number>1</text:page-number></text:p>'
        '</draw:text-box></draw:frame></presentation:notes></draw:page>'
        '<draw:page draw:name="page2"><draw:frame><draw:text-box>'
        '<text:p>Budget<text:s text:c="3"/>approved by the council</text:p>'
        '<text:p><![CDATA[Opening hours <extended> on weekends]]></text:p>'
        '</draw:text-box></draw:frame></draw:page>'
        '</office:presentation></office:body></office:document-content>')
    write_zip(path, [("mimetype", mime), ("META-INF/manifest.xml", manifest(mime)), ("content.xml", content)])


# MARK: Broken on purpose

def ole_xlsx(path):
    """An encrypted Office file is an OLE compound file, whatever its extension says."""
    with open(path, "wb") as f:
        f.write(bytes.fromhex("D0CF11E0A1B11AE1") + bytes(504))


def not_a_zip(path):
    with open(path, "wb") as f:
        f.write(b"This presentation was saved as plain text by mistake.\n")


def pptx_without_presentation(path):
    write_zip(path, [("_rels/.rels", rels(("rId1", f"{REL}/officeDocument", "ppt/presentation.xml")))])


# MARK: HTML, and rich text through textutil

PAGE = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Birdwatching guide &mdash; head title</title>
<style>body { font-family: Georgia, serif; } .hidden { display: none; }</style>
</head>
<body>
<script>console.log("this script text must not be read");</script>
<!-- a comment the reader drops -->
<h1>Birdwatching on the estuary</h1>
<p>Arrive an hour before high tide, when the waders are pushed close to the hides.
Bring binoculars &amp; a flask of tea; the wind off the water is cold.</p>
<p>Look for redshank, curlew&nbsp;and the occasional avocet &ndash; their upturned bills are unmistakable&hellip;</p>
<h2>What to listen for</h2>
<ul>
<li>The curlew&#39;s rising call</li>
<li>Oystercatchers&#x2019; piping at dusk</li>
<li>Caf&#233; regulars quoting &quot;the old warden&quot;</li>
</ul>
<table>
<tr><td>Species</td><td>Best month</td></tr>
<tr><td>Brent goose</td><td>January</td></tr>
</table>
<div>Tags: &lt;estuary&gt; &apos;winter&apos; &#99999999; end</div>
<STYLE>p { color: red; }</STYLE>
</body>
</html>
"""

RICH = """<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Hiking club newsletter</title></head>
<body>
<h1>Hiking club newsletter</h1>
<p>The autumn walk follows the ridge above the reservoir, then drops through the beech woods to the village pub for lunch.</p>
<p>Bring waterproofs: the forecast promises showers after noon.</p>
<ul><li>Meet at the station at 8:30</li><li>Bus back at 17:10</li></ul>
<table border="1"><tr><td>Walk</td><td>Distance</td></tr><tr><td>Ridge loop</td><td>14 km</td></tr></table>
<p>Questions to the secretary &mdash; Café Nord, every Tuesday.</p>
</body></html>
"""


def textutil(source, fmt, dest):
    subprocess.run(["/usr/bin/textutil", "-format", "html", "-convert", fmt, "-output", dest, source], check=True)


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: make_office.py <out_dir>")
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    p = lambda name: os.path.join(out, name)

    xlsx(p("Field trip budget.xlsx"))
    pptx(p("Solar lantern launch.pptx"))
    empty_pptx(p("Empty deck.pptx"))
    ods(p("Seed inventory.ods"))
    odp(p("Library renovation.odp"))
    ole_xlsx(p("Locked budget.xlsx"))
    not_a_zip(p("Saved as text.pptx"))
    pptx_without_presentation(p("Missing parts.pptx"))

    with open(p("Birdwatching guide.html"), "w", encoding="utf-8") as f:
        f.write(PAGE)
    with tempfile.TemporaryDirectory() as tmp:
        source = os.path.join(tmp, "newsletter.html")
        with open(source, "w", encoding="utf-8") as f:
            f.write(RICH)
        for fmt in ["odt", "docx", "doc", "rtf"]:
            textutil(source, fmt, p(f"Hiking club newsletter.{fmt}"))
    print("ok")


if __name__ == "__main__":
    main()
