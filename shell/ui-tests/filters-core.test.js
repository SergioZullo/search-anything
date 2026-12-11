// Run: node --test shell/ui-tests/   (no dependencies)
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const core = require("../ui/filters-core.js");

// The shapes the shell answers (shell/src-tauri/src/main.rs, "Filters and limits").
const PRESET_ANSWER = [
  { name: "dependencies", on: true, default: true, reason: "dependencies", patterns: ["node_modules/", "venv/"] },
  { name: "build_output", on: true, default: true, reason: "build output", patterns: ["build/", "dist/"] },
  { name: "generated_code", on: true, default: true, reason: "generated code", patterns: ["*.g.cs"] },
  { name: "bundled_libraries", on: true, default: true, reason: "bundled web library", patterns: ["**/wwwroot/lib/"] },
  { name: "editor_folders", on: true, default: true, reason: "editor or tool folder", patterns: [".vs/", ".idea/"] },
  { name: "maybe_source", on: false, default: false, reason: "bin, packages or lib folder", patterns: ["bin/"] },
];

const FILTERS_ANSWER = {
  ignore: "node_modules/\n*.min.js",
  presets: PRESET_ANSWER,
  codeTypes: { only: ["cs", "html"] },
  skipTypes: ["heic"],
  mostLines: 5000,
};

// The draft as the page keeps it: presets as booleans by name.
const SAVED = {
  ignore: "node_modules/\n*.min.js",
  presets: { dependencies: true, build_output: true, generated_code: true, bundled_libraries: true,
             editor_folders: true, maybe_source: false },
  codeTypes: { only: ["cs", "html"] },
};

const LIMITS_ANSWER = {
  limits: { memoryMb: 400, threads: 2, share: "balanced", indexOnBattery: true, minBatteryPercent: 20,
            indexHoursOn: false, indexHours: { start: 60, end: 420 }, pauseOnLowPower: true,
            quietWhenPersonActive: false },
  defaults: { memoryMb: 400, threads: 2 },
  changes: [],
  ranges: { memoryMb: [300, 4096], minBatteryPercent: [0, 95], threads: [1, 6] },
};

// MARK: Reading the answers

test("the filters answer becomes a draft with every preset as a boolean by name", () => {
  const read = core.readFilters(FILTERS_ANSWER);
  assert.deepEqual(read.presets, SAVED.presets);
  assert.equal(read.ignore, FILTERS_ANSWER.ignore);
  assert.deepEqual(read.codeTypes, { only: ["cs", "html"] });
});

test("presets are listed in the answer's order, with a title from the map", () => {
  const list = core.readPresetList(FILTERS_ANSWER);
  assert.deepEqual(list.map((preset) => preset.key), PRESET_ANSWER.map((preset) => preset.name));
  assert.equal(list[0].title, "Dependencies");
  assert.equal(list[0].on, true);
  assert.deepEqual(list[0].patterns, ["node_modules/", "venv/"]);
});

test("a preset the map does not know still shows, with its name made readable", () => {
  const answer = { ...FILTERS_ANSWER, presets: [{ name: "vendored_assets", on: true, default: false, reason: "vendored assets", patterns: [] }] };
  const [preset] = core.readPresetList(answer);
  assert.equal(preset.title, "Vendored assets");
  assert.equal(preset.line, "vendored assets");
  assert.equal(core.readFilters(answer).presets.vendored_assets, true);
});

test("codeTypes is All or the list, lowercased and without repeats", () => {
  assert.equal(core.readFilters({ codeTypes: "all" }).codeTypes, "all");
  assert.deepEqual(core.readFilters({ codeTypes: { only: [".CS", "cs", "Html"] } }).codeTypes, { only: ["cs", "html"] });
  assert.equal(core.readFilters(null).ignore, "");
});

// MARK: Draft against saved

test("a draft equal to the saved filters is not changed", () => {
  assert.equal(core.filtersChanged(structuredClone(SAVED), SAVED), false);
});

test("the order of the types alone is not a change", () => {
  const draft = { ...structuredClone(SAVED), codeTypes: { only: ["html", "cs"] } };
  assert.equal(core.filtersChanged(draft, SAVED), false);
});

test("the case or a leading dot of a typed type is not a change, after normalizing", () => {
  const draft = { ...structuredClone(SAVED), codeTypes: { only: [".CS", "html", "cs"] } };
  assert.equal(core.filtersChanged(core.readFilters(draft), SAVED), false);
});

test("an edited ignore list is a change, even by one character", () => {
  assert.equal(core.filtersChanged({ ...SAVED, ignore: "node_modules/\n*.min.js\n" }, SAVED), true);
});

test("a switched preset is a change", () => {
  assert.equal(core.filtersChanged({ ...SAVED, presets: { ...SAVED.presets, maybe_source: true } }, SAVED), true);
});

test("All types against Only these is a change, and an empty list is not All", () => {
  assert.equal(core.filtersChanged({ ...SAVED, codeTypes: "all" }, SAVED), true);
  assert.equal(core.filtersChanged({ ...SAVED, codeTypes: { only: [] } }, SAVED), true);
  assert.equal(core.filtersChanged({ ...SAVED, codeTypes: { only: [] } }, { ...SAVED, codeTypes: "all" }), true);
});

test("Only these with nothing chosen cannot be saved; All and one type can", () => {
  assert.equal(core.typesReady("all"), true);
  assert.equal(core.typesReady({ only: ["cs"] }), true);
  assert.equal(core.typesReady({ only: [] }), false);
});

// MARK: Parsing typed extensions

test("typed extensions are lowercased, without dots or stars", () => {
  assert.deepEqual(core.parseTypes(".CS"), ["cs"]);
  assert.deepEqual(core.parseTypes("*.cs"), ["cs"]);
  assert.deepEqual(core.parseTypes("cs, html"), ["cs", "html"]);
});

test("duplicates and empty entries are dropped, keeping the first order", () => {
  assert.deepEqual(core.parseTypes("cs, CS  .cs,,  ; html html"), ["cs", "html"]);
  assert.deepEqual(core.parseTypes(""), []);
  assert.deepEqual(core.parseTypes(" , * , ."), []);
});

test("toggling a type on or off keeps the others", () => {
  assert.deepEqual(core.toggleType({ only: ["cs", "html"] }, "cs", false), { only: ["html"] });
  assert.deepEqual(core.toggleType({ only: ["html"] }, "cs", true), { only: ["html", "cs"] });
  assert.equal(core.toggleType("all", "cs", false), "all");
});

test("switching to Only these starts from the usual types, and All drops them", () => {
  assert.deepEqual(core.switchTypes("all", "only").only, core.USUAL_TYPES);
  assert.equal(core.switchTypes({ only: ["cs"] }, "all"), "all");
  assert.deepEqual(core.switchTypes({ only: ["cs"] }, "only"), { only: ["cs"] });
});

test("added types join the list without repeats", () => {
  assert.deepEqual(core.addTypes({ only: ["cs"] }, "*.CS, vb"), { only: ["cs", "vb"] });
});

// MARK: Problems by line

test("problems are placed by line and worded Line n: problem", () => {
  const result = core.problemLines([
    { line: 3, text: "a\\", kind: "invalid", problem: "a pattern can't end in \\" },
    { line: 1, text: "!", kind: "invalid", problem: "empty negation" },
  ]);
  assert.deepEqual(result.lines, [
    { line: 1, text: "Line 1: empty negation" },
    { line: 3, text: "Line 3: a pattern can't end in \\" },
  ]);
  assert.equal(result.more, 0);
});

test("the too-many problem is shown once, not once per line", () => {
  const result = core.problemLines([
    { line: 5000, text: "x", kind: "too_many", problem: "only the first 5000 lines are used" },
    { line: 5001, text: "y", kind: "too_many", problem: "only the first 5000 lines are used" },
  ]);
  assert.equal(result.lines.length, 1);
  assert.equal(result.lines[0].text, "Line 5000: only the first 5000 lines are used");
});

test("badly shaped problems are left out, and a long list is cut", () => {
  assert.deepEqual(core.problemLines([{ line: "x", problem: "m" }, null, { line: 2 }]).lines, []);
  const many = Array.from({ length: 60 }, (_, index) => ({ line: index + 1, kind: "invalid", problem: "m" }));
  const cut = core.problemLines(many);
  assert.equal(cut.lines.length, core.PROBLEM_LIMIT);
  assert.equal(cut.more, 60 - core.PROBLEM_LIMIT);
});

// MARK: Count results

const COUNT_TWO_ROOTS = {
  roots: [
    { root: "/a", kept: 30000, keptByType: { cs: 20000, md: 10000 },
      removed: { "build output": { files: 100, byType: { cs: 100 } }, dependencies: { files: 50, byType: {} } } },
    { root: "/b", kept: 29274, keptByType: { cs: 1000, ts: 2000 },
      removed: { "build output": { files: 20, byType: {} }, "other type": { files: 900, byType: {} } } },
  ],
  atLeast: false,
  unavailable: [],
};

test("the totals, the table and the chips add up over the roots", () => {
  const totals = core.countTotals(COUNT_TWO_ROOTS);
  assert.equal(totals.kept, 59274);
  assert.equal(totals.leftOut, 1070);
  assert.deepEqual(totals.rows, [
    { reason: "other type", count: 900 },
    { reason: "build output", count: 120 },
    { reason: "dependencies", count: 50 },
  ]);
  assert.deepEqual(totals.byType, { cs: 21000, md: 10000, ts: 2000 });
  assert.equal(totals.noRoots, false);
});

test("the summary reads at least when the count stopped early, and says why", () => {
  assert.equal(core.countSummary(59274, 1070, false), "59,274 files would be scanned, 1,070 left out");
  assert.equal(core.countSummary(59274, 1070, true), "at least 59,274 files would be scanned, at least 1,070 left out");
  assert.equal(core.countTotals({ ...COUNT_TWO_ROOTS, atLeast: true }).atLeast, true);
});

test("folders that could not be looked in are counted and named", () => {
  const totals = core.countTotals({ ...COUNT_TWO_ROOTS, unavailable: ["/c", "/d"] });
  assert.equal(totals.unavailable.length, 2);
  assert.equal(core.unavailableText(2), "Couldn't look in 2 folders");
  assert.equal(core.unavailableText(1), "Couldn't look in 1 folder");
});

test("a count with no roots has nothing to show", () => {
  assert.equal(core.countTotals({ roots: [], atLeast: false, unavailable: [] }).noRoots, true);
});

test("the table holds twelve rows: the eleven largest, then and N more with their files", () => {
  const removed = {};
  for (let index = 1; index <= 15; index += 1) removed[`reason ${index}`] = { files: index, byType: {} };
  const totals = core.countTotals({ roots: [{ root: "/a", kept: 1, keptByType: {}, removed }], atLeast: false, unavailable: [] });
  assert.equal(totals.rows.length, core.TABLE_ROWS);
  assert.equal(core.TABLE_ROWS, 12);
  assert.deepEqual(totals.rows[0], { reason: "reason 15", count: 15 });
  assert.deepEqual(totals.rows[11], { reason: "and 4 more", count: 10, more: 4 });
});

test("equal rows keep a stable order by name", () => {
  const removed = { b: { files: 2, byType: {} }, a: { files: 2, byType: {} }, c: { files: 5, byType: {} } };
  const totals = core.countTotals({ roots: [{ root: "/a", kept: 1, keptByType: {}, removed }], atLeast: false, unavailable: [] });
  assert.deepEqual(totals.rows.map((row) => row.reason), ["c", "a", "b"]);
});

// MARK: Stale answers

test("only the newest request may show its answer", () => {
  const latest = core.sequencer();
  const first = latest.next();
  const second = latest.next();
  assert.equal(latest.isCurrent(first), false);
  assert.equal(latest.isCurrent(second), true);
});

test("cancelling makes every answer in flight stale", () => {
  const latest = core.sequencer();
  const pending = latest.next();
  latest.cancel();
  assert.equal(latest.isCurrent(pending), false);
});

// MARK: Limits

test("the limits draft is the limits object alone: the defaults, changes and ranges are left out", () => {
  const answer = { ...LIMITS_ANSWER, extra: "not a limit" };
  assert.deepEqual(core.limitsOf(answer), LIMITS_ANSWER.limits);
});

test("an edit changes one known field, makes a new object, and adds no field", () => {
  const before = core.limitsOf(LIMITS_ANSWER);
  const after = core.setLimit(before, "threads", 4);
  assert.equal(before.threads, 2);
  assert.equal(after.threads, 4);
  assert.deepEqual(Object.keys(after), Object.keys(before));
  assert.equal(core.setLimit(before, "notAField", 1), before);
  assert.equal(core.limitsChanged(before, after), true);
  assert.equal(core.limitsChanged(before, { ...before }), false);
});

test("the changes the shell made come back exactly as its texts", () => {
  const texts = ["memoryMb: 9999 is not allowed (300 to 4096 MB); using 4096"];
  assert.deepEqual(core.limitChanges({ ...LIMITS_ANSWER, changes: texts }), texts);
  assert.deepEqual(core.limitChanges(LIMITS_ANSWER), []);
});

test("the ranges come from the answer, with fallbacks only when it has none", () => {
  const ranges = core.limitRanges(LIMITS_ANSWER);
  assert.deepEqual(ranges.memoryMb, [300, 4096]);
  assert.deepEqual(ranges.threads, [1, 6]);
  assert.deepEqual(core.limitRanges({}).threads, [1, 8]);
});

test("the memory slider stops every 50 MB from the minimum, and its last stop is the maximum", () => {
  const range = [300, 4096];
  const stops = core.memoryStops(range);
  assert.equal(stops, 76);
  assert.equal(core.memoryAt(0, range), 300);
  assert.equal(core.memoryAt(2, range), 400);
  assert.equal(core.memoryAt(75, range), 4050);
  assert.equal(core.memoryAt(stops, range), 4096);
  assert.equal(core.memoryIndex(400, range), 2);
  assert.equal(core.memoryIndex(4000, range), 74);
  assert.equal(core.memoryIndex(4096, range), stops);
});

test("typed numbers are whole numbers or nothing", () => {
  assert.equal(core.wholeNumber("12"), 12);
  assert.equal(core.wholeNumber("1.5"), null);
  assert.equal(core.wholeNumber(""), null);
});
