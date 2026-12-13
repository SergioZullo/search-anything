// Run: node --test shell/ui-tests/   (no dependencies)
// The "Describe documents" switch: its note, and that its markup and calls are wired as the other switches are.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const core = require("../ui/describe-core.js");

const UI = path.join(__dirname, "..", "ui");
const HTML = fs.readFileSync(path.join(UI, "settings.html"), "utf8");
const JS = fs.readFileSync(path.join(UI, "settings.js"), "utf8");

test("the note names the download until the model is here", () => {
  assert.match(core.describeNote({ state: "none" }), /Downloads 1\.3 GB once\.$/);
  assert.match(core.describeNote(undefined), /Downloads 1\.3 GB once\.$/);
});

test("once the model is ready the note doesn't mention the download", () => {
  const note = core.describeNote({ state: "ready" });
  assert.equal(note, "A local model writes a sentence about each document, so you can find it by what it's about.");
  assert.doesNotMatch(note, /Downloads/);
});

test("the switch is in the Folders tab, after the file types note, with the options' markup", () => {
  const folders = HTML.slice(HTML.indexOf('id="folders"'), HTML.indexOf('id="filters"'));
  const types = folders.indexOf("Skip these file types");
  const at = folders.indexOf('id="describe-documents"');
  assert.ok(types >= 0 && at > types, "after the file types note");
  assert.match(folders, /<div class="option">\s*<input type="checkbox" id="describe-documents">/);
  assert.match(folders, /<span class="name">Describe documents<\/span>/);
  assert.match(folders, /<span class="info" id="describe-info"><\/span>/);
});

test("the page loads the note's script before settings.js", () => {
  assert.ok(HTML.indexOf('src="describe-core.js"') < HTML.indexOf('src="settings.js"'));
});

test("the switch reflects the saved setting and the model, and saves through set_describe_documents", () => {
  assert.match(JS, /\$\("describe-documents"\)\.checked = Boolean\(info\.describeDocuments\)/);
  assert.match(JS, /\$\("describe-info"\)\.textContent = describeNote\(info\.code\?\.purposeModel\)/);
  assert.match(JS, /invoke\("set_describe_documents", \{ on: \$\("describe-documents"\)\.checked \}\)/);
});

test("the note is redrawn when the window opens and when the model's state changes", () => {
  assert.match(JS, /^\s*renderDescribe\(\);\s*$/m, "called from refresh()");
  assert.match(JS, /renderCode\(\);\s*\n\s*renderDescribe\(\);/, "called from the purpose-model event");
});

test("the PDF switch sits after the describe switch, with the wording from the brief", () => {
  const folders = HTML.slice(HTML.indexOf('id="folders"'), HTML.indexOf('id="filters"'));
  assert.ok(folders.indexOf('id="pdf-rust"') > folders.indexOf('id="describe-documents"'), "after the describe switch");
  assert.match(folders, /<input type="checkbox" id="pdf-rust">/);
  assert.match(folders, /<span class="name">Read PDFs with the new engine \(test\)<\/span>/);
  assert.match(folders, /<span class="info">Faster and lighter; scanned pages are found by their text, not as pictures\.<\/span>/);
});

test("the PDF switch is on for the rust engine only, and saves through set_pdf_engine with engine", () => {
  assert.match(JS, /\$\("pdf-rust"\)\.checked = info\.pdfEngine === "rust"/);
  assert.match(JS, /const engine = \$\("pdf-rust"\)\.checked \? "rust" : "swift";/);
  assert.match(JS, /invoke\("set_pdf_engine", \{ engine \}\)/);
});

test("the PDF switch reverts and says why when saving fails", () => {
  assert.match(JS, /\$\("pdf-rust"\)\.checked = !\$\("pdf-rust"\)\.checked;\s*\n\s*fail\(error\);/);
});

test("the PDF switch is redrawn when the window opens", () => {
  assert.match(JS, /^\s*renderPdf\(\);\s*$/m);
});
