#!/usr/bin/env python3
"""Word 97-2003 (.doc) samples for the docs oracle (rust/crates/docs/examples/oracle.rs), written by macOS's textutil from
HTML and RTF, so the binaries never go into the repository: English with a list, a table and a link; Arabic and Bengali
(the two scripts the testbed uses to check what search does with text that isn't Latin); a table of several rows with an empty
cell; marks that are not text (page break, line break, tab, non-breaking hyphen); fields (a link through RTF); Latin-1
letters and curly quotes (the compressed pieces); and a long document with 600 paragraphs, one of them in each script.

    scripts/testbed/make_doc.py <out_dir>

Compare with what the Swift engine reads (Cocoa, `scripts/testbed/doc_text.swift`):

    .dev/doc-oracle/bin/doc-text <out_dir> > <out_dir>/../text-oracle-doc.json
    cargo run -p docs --example oracle -- <out_dir> <out_dir>/../text-oracle-doc.json doc
"""
import os
import subprocess
import sys
import tempfile

ENGLISH = """<!DOCTYPE html><html><head><meta charset="utf-8"><title>Allotment rota</title></head><body>
<h1>Allotment rota</h1>
<p>Water the beans before eight and again after the sun goes down; the clay soil keeps the middle of the day to itself.</p>
<ul><li>Beans on the north fence</li><li>Courgettes under the cloche</li></ul>
<table border="1"><tr><td>Plot</td><td>Owner</td><td>Day</td></tr><tr><td>12</td><td>Imogen Frost</td><td>Tuesday</td></tr>
<tr><td>13</td><td></td><td>Friday</td></tr></table>
<p>See <a href="https://example.org/rota">the council's rota page</a> for the winter dates.</p>
</body></html>"""

ARABIC = """<!DOCTYPE html><html dir="rtl"><head><meta charset="utf-8"></head><body>
<h1>تقرير الاجتماع</h1>
<p>ناقش الفريق خطة الصيانة الشهرية للمباني، واتفق على إصلاح نظام التكييف قبل بداية الصيف.</p>
<p>سيقدم المهندس خالد تقريرا عن تكلفة الأعمال في الاجتماع القادم يوم الأحد.</p>
<table border="1"><tr><td>البند</td><td>التكلفة</td></tr><tr><td>التكييف</td><td>١٢٠٠٠</td></tr></table>
</body></html>"""

BENGALI = """<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>
<h1>সুন্দরবন ভ্রমণ</h1>
<p>খুলনা থেকে লঞ্চে করে আমরা তিন দিনের জন্য সুন্দরবনে গিয়েছিলাম। ম্যানগ্রোভ বনের খালে নৌকায় ঘুরে আমরা রয়েল বেঙ্গল টাইগারের পায়ের ছাপ দেখেছি।</p>
<p>রাতে লঞ্চের ছাদে বসে তারা দেখা ছিল সবচেয়ে সুন্দর অভিজ্ঞতা।</p>
</body></html>"""

LATIN1 = """<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>
<p>Café Müller serves crème brûlée; “smart quotes”, an en dash – and an em dash — and ‘single’ ones, 5 € each, naïve façade, señor, Ærø, Łódź, Ωmega.</p>
</body></html>"""

MARKS = r"""{\rtf1\ansi\deff0 {\fonttbl{\f0 Helvetica;}}
First line\line second line after a soft break.\par
Tab\tab separated\tab values.\par
Non\_breaking hyphen and an optional\-hyphen.\par
Before the page break.\page After the page break.\par
{\field{\*\fldinst HYPERLINK "https://example.org/a"}{\fldrslt The visible link text}} and then more words.\par
}"""


def long_document():
    paragraphs = []
    for i in range(600):
        paragraphs.append(f"<p>Entry {i}: the survey of station {i % 37} recorded {i * 7 % 101} birds near the estuary, "
                          f"noted for its saltmarsh, tide tables and the {['curlew', 'redshank', 'avocet'][i % 3]}.</p>")
    paragraphs.insert(100, "<p>مرحبا بكم في المحطة رقم مئة، حيث سجلنا عددا كبيرا من الطيور.</p>")
    paragraphs.insert(300, "<p>একশো নম্বর স্টেশনে আমরা অনেক পাখি দেখেছি।</p>")
    return ('<!DOCTYPE html><html><head><meta charset="utf-8"></head><body><h1>Survey log</h1>'
            + "\n".join(paragraphs) + "</body></html>")


def textutil(source, fmt, dest, kind):
    subprocess.run(["/usr/bin/textutil", "-format", kind, "-convert", fmt, "-output", dest, source], check=True)


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: make_doc.py <out_dir>")
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    samples = [("Allotment rota", ENGLISH, "html"), ("Arabic minutes", ARABIC, "html"),
               ("Bengali trip", BENGALI, "html"), ("Latin-1 marks", LATIN1, "html"),
               ("Breaks and fields", MARKS, "rtf"), ("Survey log", long_document(), "html")]
    with tempfile.TemporaryDirectory() as tmp:
        for name, body, kind in samples:
            source = os.path.join(tmp, f"{name}.{kind}")
            with open(source, "w", encoding="utf-8") as f:
                f.write(body)
            textutil(source, "doc", os.path.join(out, f"{name}.doc"), kind)
    print("ok")


if __name__ == "__main__":
    main()
