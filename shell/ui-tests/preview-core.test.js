// Run: node --test shell/ui-tests/   (no dependencies)
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const core = require("../ui/preview-core.js");

const joined = (parts) => parts.map((part) => part.text).join("");

test("a word that crosses from one token to the next is marked in both", () => {
  // `OrderService` split by the highlighter into a type and a plain tail, as `Order` + `Service` could be.
  const line = [[5, "Order"], [0, "Service"], [8, "("]];
  const ranges = core.markRanges(core.textOf(line), core.wordPattern(["orderservice"]));
  assert.deepEqual(ranges, [[0, 12]]);
  const parts = core.segments(line, ranges);
  assert.deepEqual(parts.map((part) => [part.cls, part.text, part.mark]), [[5, "Order", true], [0, "Service", true], [8, "(", false]]);
});

test("a phrase with a space crossing three tokens is one marked stretch", () => {
  const line = [[1, "public"], [0, " "], [5, "Order"]];
  const parts = core.segments(line, core.markRanges(core.textOf(line), core.wordPattern(["public order"])));
  assert.deepEqual(parts.map((part) => part.mark), [true, true, true]);
});

test("segments always add up to the line", () => {
  const line = [[1, "return"], [0, " x "], [2, '"a b"'], [8, ";"]];
  const text = core.textOf(line);
  for (const words of [["x"], ["return", "a"], ["b"], ["zzz"], []]) {
    const parts = core.segments(line, core.markRanges(text, core.wordPattern(words)));
    assert.equal(joined(parts), text);
  }
});

test("a word is only marked where it starts a word", () => {
  const ranges = core.markRanges("preorder order Order", core.wordPattern(["order"]));
  assert.deepEqual(ranges, [[9, 14], [15, 20]]);
});

test("matching ignores case and treats regex characters as plain text", () => {
  assert.deepEqual(core.markRanges("a.b A.B axb", core.wordPattern(["a.b"])), [[0, 3], [4, 7]]);
});

test("one-letter words and no words mark nothing", () => {
  assert.equal(core.wordPattern(["a", "x"]), null);
  assert.deepEqual(core.markRanges("a b c", null), []);
});

test("emoji and non-Latin letters keep their places", () => {
  const line = [[0, "😀 "], [2, '"héllo wörld"']];
  const text = core.textOf(line);
  const ranges = core.markRanges(text, core.wordPattern(["wörld"]));
  assert.equal(joined(core.segments(line, ranges)), text);
  assert.equal(text.slice(ranges[0][0], ranges[0][1]), "wörld");
});

test("a plain string line is a single plain token", () => {
  assert.deepEqual(core.tokensOf("abc"), [[0, "abc"]]);
  assert.equal(core.textOf([[1, "a"], [0, "b"]]), "ab");
});

test("the lit lines come from the result's place, the focus line strongest", () => {
  assert.deepEqual(core.litRange({ segment: "lines", loc: 12, loc_end: 40, focus: 20 }), { from: 12, to: 40, focus: 20 });
  assert.deepEqual(core.litRange({ segment: "lines", loc: 12, loc_end: 40 }), { from: 12, to: 40, focus: 12 });
  assert.deepEqual(core.litRange({ segment: "lines", loc: 7 }), { from: 7, to: 7, focus: 7 });
  assert.deepEqual(core.litRange({ segment: "lines", loc: 12, loc_end: 14, focus: 99 }), { from: 12, to: 14, focus: 14 });
  assert.equal(core.litRange({ segment: "chunk", loc: 2 }), null);
  assert.equal(core.litRange({ segment: "cells", loc: 2 }), null);
});

test("the shell is asked to center on the focus line", () => {
  assert.equal(core.aroundLine({ segment: "lines", loc: 5, loc_end: 9, focus: 7 }), 7);
  assert.equal(core.aroundLine({ segment: "chunk" }), null);
});

test("a reply that stops before the match does not cover it", () => {
  const hit = { segment: "lines", loc: 9000, loc_end: 9010 };
  assert.equal(core.coversMatch({ first: 1, lines: new Array(5000).fill("x") }, hit), false);
  assert.equal(core.coversMatch({ first: 6500, lines: new Array(5000).fill("x") }, hit), true);
  assert.equal(core.coversMatch({ first: 1, lines: [] }, { segment: "chunk" }), true);
});

test("lines are built from the focus outward and every line once", () => {
  const order = core.buildOrder(2000, 1000, 500, 160);
  assert.deepEqual(order[0], [947, 1107]);
  const seen = new Array(2000).fill(0);
  for (const [from, to] of order) for (let at = from; at < to; at += 1) seen[at] += 1;
  assert.ok(seen.every((count) => count === 1));
});

test("a focus near the ends and short files are covered", () => {
  for (const [count, focus] of [[10, 0], [10, 9], [1, 0], [0, 0], [5000, 4999], [5000, 0]]) {
    const seen = new Array(count).fill(0);
    for (const [from, to] of core.buildOrder(count, focus, 500, 160)) for (let at = from; at < to; at += 1) seen[at] += 1;
    assert.ok(seen.every((times) => times === 1), `${count} ${focus}`);
  }
});

test("the first marked line is found across tokens", () => {
  const lines = ["nothing", [[0, "x "], [1, "ret"], [0, "urn"]]];
  assert.equal(core.firstMarked(lines, core.wordPattern(["return"])), 1);
  assert.equal(core.firstMarked(lines, core.wordPattern(["absent"])), -1);
});

test("code and text documents get the file's preview; PDFs, Office files and cells do not", () => {
  assert.equal(core.previewKind({ kind: "code", segment: "lines" }, "cs"), "code");
  assert.equal(core.previewKind({ kind: "code", segment: "cells" }, "ipynb"), null);
  assert.equal(core.previewKind({ kind: "doc", segment: "chunk" }, "md"), "text");
  assert.equal(core.previewKind({ kind: "doc", segment: "chunk" }, "txt"), "text");
  assert.equal(core.previewKind({ kind: "doc", segment: "chunk" }, "docx"), null);
  assert.equal(core.previewKind({ kind: "pdf", segment: "page" }, "pdf"), null);
  assert.equal(core.previewKind({ kind: "image", segment: "image" }, "png"), null);
  assert.equal(core.previewKind({ kind: "audio", segment: "audio" }, "mp3"), null);
});

test("only http, https and mailto links may go to the opener", () => {
  for (const good of ["http://a.b", "https://a.b/c", "HTTPS://A.B", "mailto:me@a.b"]) assert.equal(core.allowedHref(good), true, good);
  for (const bad of ["javascript:alert(1)", " javascript:1", "JaVaScRiPt:1", "data:text/html,x", "file:///etc/passwd", "./a.md", "//x.y",
                     "https://a b", "https://a\nb", "", null]) {
    assert.equal(core.allowedHref(bad), false, String(bad));
  }
});

test("the class names are the twelve the shell sends and the cut mark", () => {
  assert.equal(core.CLASS_NAMES.length, 13);
  assert.deepEqual(core.CLASS_NAMES.slice(0, 3), ["plain", "keyword", "string"]);
  assert.equal(core.CLASS_NAMES[12], "cut");
});

test("line counts read as people say them", () => {
  assert.equal(core.linesLabel(1), "1 line");
  assert.equal(core.linesLabel(5000), "5,000 lines");
});

test("a selection is put back at the same character after the pieces are rebuilt in other cuts", () => {
  // "public class A" cut as [public][ ][class][ A] then as [public class][ A]
  const text = "public class A";
  const before = [6, 1, 5, 2];
  const after = [12, 2];
  for (let offset = 0; offset <= text.length; offset += 1) {
    const old = core.pieceAt(before, offset);
    const absolute = before.slice(0, old.index).reduce((a, b) => a + b, 0) + old.offset;
    assert.equal(absolute, offset);
    const found = core.pieceAt(after, offset);
    assert.equal(after.slice(0, found.index).reduce((a, b) => a + b, 0) + found.offset, offset);
  }
});

test("pieceAt keeps a boundary in the piece before it and never runs off the end", () => {
  assert.deepEqual(core.pieceAt([3, 4], 3), { index: 0, offset: 3 });
  assert.deepEqual(core.pieceAt([3, 4], 4), { index: 1, offset: 1 });
  assert.deepEqual(core.pieceAt([3, 4], 99), { index: 1, offset: 4 });
  assert.deepEqual(core.pieceAt([3, 4], -5), { index: 0, offset: 0 });
  assert.equal(core.pieceAt([], 2), null);
});

test("a text document longer than what was read is shown only when its matched words are in the part read", () => {
  const pattern = core.wordPattern(["cancelled"]);
  const hit = { segment: "chunk" };
  const read = (lines, truncated) => ({ first: 1, lines, truncated });
  assert.equal(core.coversMatch(read(["a cancelled order"], true), hit, pattern), true);
  assert.equal(core.coversMatch(read(["nothing here"], true), hit, pattern), false);
  assert.equal(core.coversMatch(read(["nothing here"], false), hit, pattern), true);
});
