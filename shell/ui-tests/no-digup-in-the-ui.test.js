// Nothing the person sees names DigUp, the app RayDex was made from: not the page's text, not the strings its scripts show.
// Comments and the names of files may; the strings and the markup may not.
"use strict";
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

const ui = path.join(__dirname, "..", "ui");

/// The string literals of a script, with its comments left out (a small scanner: quotes, template text, // and /* */).
function stringsOf(source) {
  const found = [];
  let i = 0;
  while (i < source.length) {
    const c = source[i], next = source[i + 1];
    if (c === "/" && next === "/") {
      while (i < source.length && source[i] !== "\n") i += 1;
    } else if (c === "/" && next === "*") {
      const end = source.indexOf("*/", i + 2);
      i = end < 0 ? source.length : end + 2;
    } else if (c === '"' || c === "'" || c === "`") {
      let text = "";
      i += 1;
      while (i < source.length && source[i] !== c) {
        if (source[i] === "\\") { text += source[i + 1] || ""; i += 2; continue; }
        text += source[i];
        i += 1;
      }
      i += 1;
      found.push(text);
    } else {
      i += 1;
    }
  }
  return found;
}

/// The text of a page's markup: no comments, no tags, and the words in attributes that are shown (title, placeholder, aria-label).
function wordsOf(html) {
  const bare = html.replace(/<!--[\s\S]*?-->/g, "").replace(/<(script|style)[\s\S]*?<\/\1>/g, "");
  const attributes = [...bare.matchAll(/\b(?:title|placeholder|aria-label|alt)="([^"]*)"/g)].map((m) => m[1]);
  return [bare.replace(/<[^>]*>/g, " "), ...attributes];
}

test("no page names DigUp in what it shows", () => {
  for (const name of fs.readdirSync(ui).filter((file) => file.endsWith(".html"))) {
    for (const text of wordsOf(fs.readFileSync(path.join(ui, name), "utf8"))) {
      assert.doesNotMatch(text, /digup/i, `${name}`);
    }
  }
});

test("no script shows a string that names DigUp", () => {
  for (const name of fs.readdirSync(ui).filter((file) => file.endsWith(".js"))) {
    for (const text of stringsOf(fs.readFileSync(path.join(ui, name), "utf8"))) {
      assert.doesNotMatch(text, /digup/i, `${name}: ${text}`);
    }
  }
});

test("the scanner finds strings and skips comments", () => {
  assert.deepStrictEqual(stringsOf('a("x"); // "no"\n/* "no" */ b(`y ${1}`, \'z\\\'\')'), ["x", "y ${1}", "z'"]);
});
