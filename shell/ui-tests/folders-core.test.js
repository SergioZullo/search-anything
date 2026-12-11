// Run: node --test shell/ui-tests/   (no dependencies)
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const core = require("../ui/folders-core.js");

const USUAL = ["/Users/a/Documents", "/Users/a/Pictures", "/Users/a/Downloads"];

test("with no folder checked, no listed folder is looked at", () => {
  const searched = () => false;
  assert.deepEqual(core.foldersToLookAt(USUAL, searched, () => false), []);
});

test("only the folder that was checked is looked at, and once", () => {
  const searched = (row) => row === "/Users/a/Pictures";
  assert.deepEqual(core.foldersToLookAt(USUAL, searched, () => false), ["/Users/a/Pictures"]);
  assert.deepEqual(core.foldersToLookAt(USUAL, searched, (row) => row === "/Users/a/Pictures"), []);
});

test("the button that goes on waits for a folder on a first launch", () => {
  const step = core.foldersStep({ firstTime: true, searched: 0, last: false });
  assert.equal(step.disabled, true);
  assert.equal(step.label, "Continue");
  assert.equal(step.hint, core.HINT_NO_FOLDER);
});

test("with a folder chosen the button starts indexing", () => {
  const step = core.foldersStep({ firstTime: true, searched: 1, last: false });
  assert.deepEqual([step.disabled, step.label, step.hint], [false, "Start indexing", ""]);
});

test("Choose Folders… later saves, and saving waits for a folder too", () => {
  assert.equal(core.foldersStep({ firstTime: false, searched: 0, last: false }).disabled, true);
  assert.deepEqual([core.foldersStep({ firstTime: false, searched: 2, last: false }).label,
                    core.foldersStep({ firstTime: false, searched: 2, last: false }).disabled], ["Save", false]);
});

test("a folder the shell was refused is refused, whatever an engine says of it", () => {
  assert.equal(core.accessOf({ unreadable: false }, { state: "refused" }), "refused");
  assert.equal(core.accessOf({ unreadable: true }, { state: "readable" }), "readable", "allowed since");
});

test("an engine's unreadable folder is refused when the shell hasn't looked", () => {
  assert.equal(core.accessOf({ unreadable: true, missing: false }, null), "refused");
});

test("a folder not connected is missing, not refused", () => {
  assert.equal(core.accessOf({ missing: true }, null), "missing");
  assert.equal(core.accessOf({ missing: true }, { state: "missing" }), "missing");
});

test("a folder with a summary and no trouble is readable; no summary at all is too", () => {
  assert.equal(core.accessOf({ missing: false, unreadable: false }, null), "readable");
  assert.equal(core.accessOf(null, null), "readable");
});

test("files left out by type are counted as left out, with their reasons", () => {
  const leftOut = { "other type": 297, "app or bundle": 4 };
  assert.equal(core.leftOutLabel(leftOut), "301 left out");
  assert.deepEqual(core.reasonLines(leftOut, {}), ["297 of types Search Anything doesn't read", "4 inside apps or bundles"]);
});

test("folders not opened are not added to the files left out", () => {
  const leftOut = { "other type": 5, "folders node_modules": 3, "folder: .git": 2 };
  assert.equal(core.leftOutLabel(leftOut), "5 left out");
  assert.deepEqual(core.leftOutTotals(leftOut), { files: 5, folders: 5 });
});

test("both engines' words for folders not opened read the same", () => {
  const lines = core.reasonLines({ "folders node_modules": 3, "folder: build": 2 }, {});
  assert.deepEqual(lines, ["3 folders weren't opened (node_modules)", "2 folders weren't opened (build)"]);
});

test("nothing left out says nothing", () => {
  assert.equal(core.leftOutLabel({}), null);
  assert.equal(core.leftOutLabel(undefined), null);
});

test("files skipped once read keep their own line", () => {
  assert.deepEqual(core.reasonLines({}, { "too large": 2 }), ["2 skipped: too large"]);
});
