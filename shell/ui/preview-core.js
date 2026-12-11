// What the preview of a text file works out without touching the page: which lines of the reply are lit, where the
// query's words are (also when one crosses from one token to the next), how a line splits at those words, in what order
// the lines are built, and which results get this preview at all. No DOM and no Tauri here, so `node --test
// shell/ui-tests/` runs it; preview.js draws.
"use strict";

/// The token classes in the order the shell sends them (preview.rs `Class`). The page's CSS has one rule for each.
const CLASS_NAMES = ["plain", "keyword", "string", "comment", "number", "type", "function", "constant", "operator", "tag",
                     "attribute", "variable", "cut"];

/// Extensions of the documents (`segment: "chunk"`) that are text a person wrote: they get the same view as code. PDFs,
/// Office files, pictures, audio and video are not here and stay as they were.
const TEXT_EXTENSIONS = new Set(["txt", "text", "md", "markdown", "mdown", "markdn", "html", "htm", "csv", "tsv", "log"]);

/// Which preview a result gets: "code" (its lines in the file), "text" (a text document), or null (the old preview).
function previewKind(hit, extension) {
  if (hit.kind === "code") return hit.segment === "lines" ? "code" : null;
  if (hit.segment === "chunk" && TEXT_EXTENSIONS.has(extension)) return "text";
  return null;
}

/// A line as `[class, text]` pairs: the shell sends a string for a line with no color.
function tokensOf(line) {
  return typeof line === "string" ? [[0, line]] : line;
}

/// In which of the text pieces whose lengths are `lengths` the character `offset` falls, and where in it: how a selection
/// is put back after the pieces were rebuilt. A boundary belongs to the piece before it. None when there are no pieces.
function pieceAt(lengths, offset) {
  let rest = Math.max(0, offset);
  for (let index = 0; index < lengths.length; index += 1) {
    if (rest <= lengths[index]) return { index, offset: rest };
    rest -= lengths[index];
  }
  return lengths.length ? { index: lengths.length - 1, offset: lengths[lengths.length - 1] } : null;
}

function textOf(line) {
  return typeof line === "string" ? line : line.map((token) => token[1]).join("");
}

/// The words as one pattern, matching where a word starts (not inside another, as the other previews mark them), or null.
function wordPattern(words) {
  const unique = [...new Set(words.map((word) => word.toLowerCase()).filter((word) => word.length > 1))];
  if (!unique.length) return null;
  const escaped = unique.sort((a, b) => b.length - a.length).map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  return new RegExp(`(?<![\\p{L}\\p{N}])(?:${escaped.join("|")})`, "giu");
}

/// Where the words are in a line's text, as [start, end) pairs in order (touching ones joined). The line is searched
/// whole, so a word that crosses from one token to the next is found.
function markRanges(text, pattern) {
  if (!pattern) return [];
  pattern.lastIndex = 0;
  const ranges = [];
  for (let found = pattern.exec(text); found; found = pattern.exec(text)) {
    if (!found[0]) {
      pattern.lastIndex += 1;
      continue;
    }
    const end = found.index + found[0].length;
    const last = ranges[ranges.length - 1];
    if (last && found.index <= last[1]) last[1] = Math.max(last[1], end);
    else ranges.push([found.index, end]);
  }
  return ranges;
}

/// A line's tokens cut at the edges of `ranges`: [{cls, text, mark}] that add up to the line.
function segments(line, ranges) {
  const out = [];
  let offset = 0, next = 0;
  for (const [cls, text] of tokensOf(line)) {
    const end = offset + text.length;
    let at = offset;
    while (at < end) {
      while (next < ranges.length && ranges[next][1] <= at) next += 1;
      const range = ranges[next];
      if (!range || range[0] >= end) {
        out.push({ cls, text: text.slice(at - offset), mark: false });
        at = end;
      } else if (range[0] > at) {
        out.push({ cls, text: text.slice(at - offset, range[0] - offset), mark: false });
        at = range[0];
      } else {
        const stop = Math.min(range[1], end);
        out.push({ cls, text: text.slice(at - offset, stop - offset), mark: true });
        at = stop;
      }
    }
    offset = end;
  }
  return out;
}

/// The lines a code result matched, from its place: {from, to, focus} (line numbers, from 1), or null when it has none.
/// `focus` is the line it opens at, the strongest one.
function litRange(hit) {
  if (hit.segment !== "lines" || hit.loc == null) return null;
  const from = Math.max(1, Math.trunc(hit.loc));
  const to = Math.max(from, Math.trunc(hit.loc_end ?? hit.loc));
  const focus = hit.focus != null ? Math.min(to, Math.max(from, Math.trunc(hit.focus))) : from;
  return { from, to, focus };
}

/// The line to ask the shell to center its window on: the focus line of a code result.
function aroundLine(hit) {
  const lit = litRange(hit);
  return lit ? lit.focus : null;
}

/// The first line (index) with a marked word, for a document that has no place of its own, or -1.
function firstMarked(lines, pattern) {
  if (!pattern) return -1;
  return lines.findIndex((line) => markRanges(textOf(line), pattern).length > 0);
}

/// Whether the reply has what the result matched: a result whose lines are past what the shell read (a file longer than
/// 512 KB) shows its stored stretch instead.
function coversMatch(preview, hit, pattern) {
  const lit = litRange(hit);
  // A text document (no lines in the result) longer than what was read: the match may be further in. It is shown only when
  // the words of the result are in what was read; else the stored stretch, which has the matched part, takes its place.
  if (!lit) return !preview.truncated || !pattern || firstMarked(preview.lines, pattern) >= 0;
  return lit.from <= preview.first + preview.lines.length - 1 && lit.to >= preview.first;
}

/// The order lines are built in so that the part on screen comes first: [start, end) ranges, the first around `focus`
/// (an index), then the rest in steps of `step`, below first, then above.
function buildOrder(count, focus, step, firstSize) {
  const start = Math.max(0, Math.min(count, focus - Math.floor(firstSize / 3)));
  const end = Math.min(count, start + firstSize);
  const order = [[start, end]];
  for (let at = end; at < count; at += step) order.push([at, Math.min(count, at + step)]);
  for (let at = start; at > 0; at -= step) order.push([Math.max(0, at - step), at]);
  return order;
}

/// "212 lines", "1 line".
function linesLabel(count) {
  return count === 1 ? "1 line" : `${count.toLocaleString("en-US")} lines`;
}

/// The same rule as the shell's `safe_href`: what a link may be given to the opener when clicked (http, https, mailto).
function allowedHref(url) {
  if (typeof url !== "string" || url.length > 2000 || /[\s\u0000-\u001f\u007f]/.test(url)) return false;
  return /^(https?:\/\/|mailto:)/i.test(url);
}

if (typeof module !== "undefined") {
  module.exports = { CLASS_NAMES, TEXT_EXTENSIONS, previewKind, tokensOf, textOf, pieceAt, wordPattern, markRanges, segments, litRange,
                     aroundLine, firstMarked, coversMatch, buildOrder, linesLabel, allowedHref };
}
