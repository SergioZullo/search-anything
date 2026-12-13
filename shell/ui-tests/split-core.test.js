// Run: node --test shell/ui-tests/   (no dependencies)
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const core = require("../ui/split-core.js");

const html = fs.readFileSync(path.join(__dirname, "..", "ui", "window.html"), "utf8");
const css = fs.readFileSync(path.join(__dirname, "..", "ui", "window.css"), "utf8");

test("the default is bigger than the old 324 px and follows the window", () => {
  assert.equal(core.defaultWidth(1000), 420);
  assert.equal(core.defaultWidth(2500), 620, "a very wide window stops at the ceiling");
  assert.equal(core.defaultWidth(820), 380, "the floor");
  assert.ok(core.defaultWidth(1000) > 324);
});

test("the preview is never under its minimum and the results keep theirs", () => {
  assert.equal(core.clampWidth(10, 1000), 340);
  assert.equal(core.clampWidth(900, 1000), 680, "1000 - 320 leaves the results 320");
  assert.equal(core.clampWidth(1500, 2000), 1400, "70% of a wide window");
  assert.equal(core.maxWidth(500), 340, "a tiny window still gets the minimum, never less");
});

test("a width that is not a number falls back to the default", () => {
  assert.equal(core.clampWidth(NaN, 1000), core.defaultWidth(1000));
});

test("a drag puts the divider under the pointer, within the limits", () => {
  assert.equal(core.widthFromPointer(600, 1000, 1000), 400);
  assert.equal(core.widthFromPointer(990, 1000, 1000), 340, "dragged to the right edge: the minimum");
  assert.equal(core.widthFromPointer(5, 1000, 1000), 680, "dragged to the left edge: the maximum");
});

test("the arrow keys move the divider by 16, or 64 with Shift; left grows the preview", () => {
  assert.equal(core.widthFromKey(400, "ArrowLeft", false, 1200).width, 416);
  assert.equal(core.widthFromKey(400, "ArrowRight", false, 1200).width, 384);
  assert.equal(core.widthFromKey(400, "ArrowLeft", true, 1200).width, 464);
});

test("keys stop at the limits", () => {
  assert.equal(core.widthFromKey(340, "ArrowRight", true, 1200).width, 340);
  assert.equal(core.widthFromKey(830, "ArrowLeft", true, 1200).width, 840, "70% of 1200");
  assert.equal(core.widthFromKey(400, "Home", false, 1200).width, 340);
  assert.equal(core.widthFromKey(400, "End", false, 1200).width, 840);
});

test("Enter resets, and other keys are not the divider's", () => {
  assert.deepEqual(core.widthFromKey(700, "Enter", false, 1000), { width: 420, reset: true });
  assert.equal(core.widthFromKey(400, "a", false, 1200), null);
  assert.equal(core.widthFromKey(400, "ArrowDown", false, 1200), null);
});

test("a kept width is used when it fits and refitted when the window got smaller", () => {
  assert.equal(core.widthFor(500, 1400), 500);
  assert.equal(core.widthFor(900, 1000), 680);
  assert.equal(core.widthFor(null, 1000), 420);
});

test("a kept width read from the settings must be a sane number", () => {
  assert.equal(core.keptWidth(512.4), 512);
  assert.equal(core.keptWidth(null), null);
  assert.equal(core.keptWidth("500"), null);
  assert.equal(core.keptWidth(NaN), null);
  assert.equal(core.keptWidth(50), null);
  assert.equal(core.keptWidth(99999), null);
});

test("the toolbar has Open, Open With, Show in the file manager and Copy Path, each named", () => {
  const bar = core.toolbarSpec("Finder", "⌘");
  assert.deepEqual(bar.map((button) => button.label), ["Open", "Open With", "Show in Finder", "Copy Path"]);
  assert.equal(bar.filter((button) => button.primary).length, 1);
  assert.equal(bar[0].primary, true);
  assert.match(bar[2].title, /Show in Finder.*⌘↩/, "the tooltip tells the shortcut");
  assert.ok(bar.every((button) => button.label && button.title));
  assert.ok(bar.filter((button) => button.icon).every((button) => !button.text), "icon buttons carry no visible words");
});

test("the divider is in the page between the results and the preview, a labelled separator that takes focus", () => {
  const at = (id) => html.indexOf(`id="${id}"`);
  assert.ok(at("content") < at("splitter") && at("splitter") < at("side"));
  const tag = html.match(/<div[^>]*id="splitter"[^>]*>/)[0];
  assert.match(tag, /role="separator"/);
  assert.match(tag, /aria-orientation="vertical"/);
  assert.match(tag, /tabindex="0"/);
  assert.match(tag, /aria-label="[^"]+"/);
});

test("the page loads the divider's logic before the window", () => {
  assert.ok(html.indexOf("split-core.js") > 0 && html.indexOf("split-core.js") < html.indexOf("window.js"));
});

test("the text view fills the preview column and scrolls inside it", () => {
  assert.match(css, /\.preview-picture\s*\{[^}]*flex:\s*1/);
  assert.match(css, /\.side\s*\{[^}]*flex-direction:\s*column/);
  assert.doesNotMatch(css, /\.preview-picture\.text\s*\{\s*height:\s*300px/, "no fixed 300 px any more");
});
