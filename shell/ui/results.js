// What a search result says, for the panel and the window of RayDex's Windows and Linux shell: its place ("p. 3",
// "0:06"), why it matched, its details line, where it is, and the pictures the helper renders for it. The Mac app's
// Results.swift and Previews.swift are the reference for the words.
"use strict";

const tauri = window.__TAURI__;
const invoke = (command, args) => tauri.core.invoke(command, args);
const ask = (request) => invoke("ask", { request });
const fileURL = (path) => tauri.core.convertFileSrc(path);

const isMac = /Mac/.test(navigator.platform);
const isWindows = /Win/.test(navigator.platform);
const isLinux = /Linux/.test(navigator.platform);
const MOD = isMac ? "⌘" : "Ctrl+";
const FILE_MANAGER = isMac ? "Finder" : isWindows ? "Explorer" : "Files";
// Pictures every web view shows as they are; anything else (HEIC, TIFF, RAW…) comes as JPEG from the helper.
const SHOWN_AS_IS = new Set(["jpg", "jpeg", "png", "gif", "webp", "bmp"]);
const GROUP_OF = { screenshot: "Screenshots", image: "Images", pdf: "Documents", doc: "Documents", video: "Video",
                   audio: "Audio", code: "Code" };
const KIND_TITLE = { screenshot: "Screenshot", image: "Image", pdf: "PDF", doc: "Document", audio: "Audio",
                     video: "Video", code: "Code" };

/// The home folder, for "~/Pictures" (filled in as the page starts).
let homeFolder = "";
tauri.path.homeDir().then((home) => { homeFolder = home.replace(/[\\/]$/, ""); }).catch(() => {});

/// The page or moment that matched, as a badge: "p. 3", "0:06", "♪ 0:25" (a video's sound), "L12–40" (code).
function placeOf(hit) {
  if (hit.loc == null) return null;
  switch (hit.segment) {
    case "page":
    case "page_image": return `p. ${Math.trunc(hit.loc)}`;
    case "frame": return clock(hit.loc);
    case "audio": return hit.kind === "video" ? `♪ ${clock(hit.loc)}` : clock(hit.loc);
    case "lines": {
      const first = Math.trunc(hit.loc), last = Math.trunc(hit.loc_end ?? hit.loc);
      return first === last ? `L${first}` : `L${first}–${last}`;
    }
    case "cells": return span(hit);
    default: return null;
  }
}

/// The code's name for a row, short: the last two parts of "Acme.Orders.OrderService.Cancel" ("OrderService.Cancel"),
/// with its kind ("method") for the tooltip. Null when the engine gave no name.
function symbolOf(hit) {
  const symbol = hit.info?.symbol;
  const name = typeof symbol?.name === "string" ? symbol.name : "";
  const text = name.split(".").filter(Boolean).slice(-2).join(".");
  if (!text) return null;
  return { text, kind: typeof symbol.kind === "string" ? symbol.kind : "" };
}

/// Opens a result: code in the editor at its line, a PDF at its page and a recording or video at its moment in their
/// default apps (where those apps can be told), anything else plainly.
function openResult(hit) {
  if (hit.kind === "code") return invoke("open_code", { path: hit.path, line: codeLine(hit) });
  return invoke("open_path", { path: hit.path, ...placeToOpen(hit) });
}

/// Ctrl+C on a result: the file, to paste elsewhere; but text selected in the page, or in the field before the arrows or
/// a click chose a result (`navigated`), is copied as text. True when it took the keys.
function copyResult(event, hit, navigated) {
  const field = document.activeElement;
  const fieldText = field?.selectionStart != null && field.selectionStart !== field.selectionEnd;
  // (WebKit may count the field's selected text in the page's.)
  const textSelected = fieldText ? !navigated : Boolean(window.getSelection()?.toString());
  if (!hit || textSelected) return false;
  event.preventDefault();
  invoke("copy_file", { path: hit.path }).catch(() => {});
  return true;
}

/// Where a result opens: a PDF's page past the first, a recording's or video's moment past its first second (the Mac
/// app's Moments).
function placeToOpen(hit) {
  if (hit.kind === "pdf" && (hit.segment === "page" || hit.segment === "page_image") && hit.loc > 1) {
    return { page: Math.trunc(hit.loc) };
  }
  if ((hit.kind === "video" || hit.kind === "audio") && (hit.segment === "frame" || hit.segment === "audio")
      && hit.loc >= 1) {
    return { seconds: hit.loc };
  }
  return {};
}

/// The line a code result opens at in an editor: where its stretch of lines is about (the definition a name points
/// to), else its first line; a notebook at its top (the Mac app's Moments).
function codeLine(hit) {
  return hit.segment === "lines" ? Math.max(1, Math.trunc(hit.focus ?? hit.loc ?? 1)) : 1;
}

/// The lines (or a notebook's cells) of code that matched: "lines 12–40", "cell 3".
function span(hit) {
  if (hit.loc == null) return null;
  const first = Math.trunc(hit.loc), last = Math.trunc(hit.loc_end ?? hit.loc);
  const what = hit.segment === "cells" ? ["cell", "cells"] : ["line", "lines"];
  return first === last ? `${what[0]} ${first}` : `${what[1]} ${first}–${last}`;
}

/// It matched by meaning (not only its words or name).
function matchedMeaning(hit) {
  return (hit.z ?? 0) >= 2;
}

/// Why it's here, in a few words: "Matches the picture", "Matches the frame at 0:06".
function reasonOf(hit) {
  const words = hit.keyword_rank != null;
  if (!matchedMeaning(hit)) return words ? "Has your words" : "Matches its name";
  const at = hit.loc != null ? clock(hit.loc) : "";
  const page = hit.loc != null ? `page ${Math.trunc(hit.loc)}` : "a page";
  switch (hit.segment) {
    case "image": return hit.kind === "screenshot" ? "Matches what's on screen" : "Matches the picture";
    case "ocr": return "Matches the text in it";
    case "frame": return `Matches the frame at ${at}`;
    case "audio": return hit.kind === "video" ? `Matches the sound at ${at}` : `Matches what's heard at ${at}`;
    case "page": return `Matches the text on ${page}`;
    case "page_image": return `Matches ${page}`;
    case "chunk": return "Matches its text";
    case "description": return "Matches its description";
    case "lines":
    case "cells": return `Matches ${span(hit) ?? "the code"}`;
    default: return "Matches its name";
  }
}

/// "Screenshot · Oct 7, 2026 · 1440 × 900 · 62 KB", "PDF · … · 463 pages, 120 read so far · 23 MB"
function details(hit) {
  const info = hit.info || {};
  const parts = [KIND_TITLE[hit.kind] || "File", dateOf(hit.modified)];
  if (info.width && info.height) parts.push(`${info.width} × ${info.height}`);
  const readTo = info.read_to != null ? Number(info.read_to) : null;
  if (info.pages) {
    const pages = Number(info.pages);
    parts.push((pages === 1 ? "1 page" : `${pages.toLocaleString()} pages`) + (readTo != null ? `, ${readTo} read so far` : ""));
  } else if (readTo != null) parts.push("partly read so far");
  if (info.lines) parts.push(Number(info.lines) === 1 ? "1 line" : `${Number(info.lines).toLocaleString()} lines`);
  if (info.duration) parts.push(clock(Number(info.duration)));
  if (hit.size > 0) parts.push(bytes(hit.size));
  return parts.join(" · ");
}

function nameOf(path) {
  return path.split(/[\\/]/).pop();
}

function extensionOf(path) {
  const name = nameOf(path);
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
}

/// Where the file is: "~/Downloads/Screenshots"; code says where it is in its repo: "billing/payments".
function folderOf(hit) {
  const folder = hit.path.slice(0, Math.max(0, hit.path.search(/[\\/][^\\/]*$/)));
  const repo = hit.info?.repo;
  if (hit.kind === "code" && repo && hit.path.startsWith(repo + "/")) {
    return folder.slice(repo.slice(0, repo.search(/[\\/][^\\/]*$/)).length + 1);
  }
  const shown = homeFolder && folder.startsWith(homeFolder) ? "~" + folder.slice(homeFolder.length) : folder;
  return isWindows ? shown.replaceAll("/", "\\") : shown;
}

function clock(seconds) {
  const total = Math.trunc(seconds);
  const two = (n) => String(n).padStart(2, "0");
  return total >= 3600 ? `${Math.trunc(total / 3600)}:${two(Math.trunc(total / 60) % 60)}:${two(total % 60)}`
                       : `${Math.trunc(total / 60)}:${two(total % 60)}`;
}

function dateOf(seconds) {
  return new Date(seconds * 1000).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

/// Sizes the way file managers count them (1 KB = 1,000 bytes): "62 KB", "2.1 MB".
function bytes(count) {
  if (count < 1000) return `${count} bytes`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = count / 1000, unit = 0;
  while (value >= 1000 && unit < units.length - 1) { value /= 1000; unit += 1; }
  return `${value >= 10 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

/// An excerpt with the words keyword search found (marked « ») in bold.
function marked(excerpt) {
  return escaped(excerpt).replace(/«([^»]*)»/g, "<b>$1</b>");
}

/// The words keyword search found in an excerpt (marked « »).
function foundWords(excerpt) {
  return [...new Set([...(excerpt || "").matchAll(/«([^»]*)»/g)].map((found) => found[1]).filter(Boolean))];
}

/// Words search doesn't look for (the engine's Searcher.stopwords, the same list): without this, "in" or "at" got marked
/// everywhere and the passage opened at the first "in" instead of the words that matched.
const STOPWORDS = new Set(["a", "an", "the", "of", "in", "on", "at", "to", "for", "with", "and", "or", "my", "me", "that", "this", "these", "those", "from", "about", "where", "what", "which", "who", "when", "is", "was", "are", "were", "be", "it", "its", "some", "any", "find", "show", "file", "files", "photo", "photos", "picture", "image", "images", "screenshot", "screenshots", "video", "videos", "pdf", "document", "documents", "recording", "এবং", "ও", "এই", "সেই", "একটি", "আমার", "থেকে", "জন্য", "সাথে", "মধ্যে", "কোথায়", "কোন", "কী", "কি", "যে", "ছবি", "স্ক্রিনশট", "ভিডিও", "ফাইল", "পিডিএফ", "في", "من", "على", "الى", "عن", "مع", "هذا", "هذه", "ذلك", "التي", "الذي", "اين", "ما", "صورة", "صور", "لقطة", "شاشة", "فيديو", "ملف", "مستند"]);

/// The query's words, as the preview marks them.
function queryWords(query) {
  return [...new Set(query.toLowerCase().split(/[^\p{L}\p{N}_]+/u).filter((word) => word.length > 1 && !STOPWORDS.has(word)))];
}

/// A passage with these words marked where they start a word.
function highlighted(text, query, more = []) {
  const words = [...new Set([...queryWords(query), ...more.map((word) => word.toLowerCase())])].filter((word) => word.length > 1);
  const html = escaped(text);
  if (!words.length) return html;
  const pattern = new RegExp(`(?<![\\p{L}\\p{N}])(${words.map((w) => escaped(w).replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|")})`, "giu");
  return html.replace(pattern, "<mark>$1</mark>");
}

/// Up to ~900 characters of a document's passage, from just before the first of the words (the Mac app's Passage).
function passageAround(text, words) {
  const lower = text.toLowerCase();
  const first = Math.min(...words.map((word) => {
    const at = lower.indexOf(word.toLowerCase());
    return at < 0 ? Infinity : at;
  }));
  let start = 0;
  if (Number.isFinite(first) && first > 200) {
    start = first - 160;
    while (start < first && !/\s/.test(text[start])) start += 1;
  }
  const shown = text.slice(start, start + 900);
  return (start > 0 ? "…" : "") + shown + (text.length - start > 900 ? "…" : "");
}

/// Arabic or Hebrew text reads from the right.
function isRightToLeft(text) {
  const letter = text.match(/\p{L}/u)?.[0];
  return letter != null && /[֐-ࣿיִ-ﻼ]/.test(letter);
}

function escaped(text) {
  return text.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
}

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

function kindIcon(kind) {
  const icon = element("div", "thumb icon");
  icon.innerHTML = ICONS[kind] || ICONS.doc;
  return icon;
}

/// The helper's JPEG of a page, a frame or a picture, asked for once per file and place. At most 256 are kept: about the
/// number of thumbnails a person scrolls through in a session, and each is a short data string. A render that fails is
/// dropped, so the next request asks again instead of leaving the thumbnail blank for the rest of the session.
const RENDER_LIMIT = 256;
const renders = new Map();
/// The files whose pages the engine keeps no pictures of (the shell says so, searchers.rs: a PDF the Rust engine reads). The
/// question is not asked again for them, and their results show the passage instead of a picture. Bounded as the renders are.
const NO_PICTURE = "keeps no pictures";
const noPicture = new Set();
function pictureRefused(path, error) {
  if (!String(error?.message ?? error).includes(NO_PICTURE)) return false;
  noPicture.add(path);
  if (noPicture.size > RENDER_LIMIT) noPicture.delete(noPicture.values().next().value);
  return true;
}
function rendered(path, kind, loc, pixels) {
  const key = `${path}|${kind}|${loc}|${pixels}`;
  const cached = renders.get(key);
  if (cached) {
    // A hit moves the key to the newest place, so the entries pushed out first are the ones nobody looked at lately.
    renders.delete(key);
    renders.set(key, cached);
    return cached;
  }
  const render = ask({ op: "render", path, kind, loc, pixels }).then((reply) => reply.image);
  renders.set(key, render);
  if (renders.size > RENDER_LIMIT) renders.delete(renders.keys().next().value);
  // Drop only this render: the key may by now hold a newer one.
  render.catch((error) => {
    pictureRefused(path, error);
    if (renders.get(key) === render) renders.delete(key);
  });
  return render;
}

/// What the helper renders for a result's picture: [kind, place], or null when it has none (documents, audio, code).
function renderOf(hit) {
  if (hit.kind === "image" || hit.kind === "screenshot") return ["image", null];
  if (hit.kind === "video") return ["video", hit.loc ?? 0.5];
  if (hit.kind === "pdf" && noPicture.has(hit.path)) return null;
  if (hit.kind === "pdf") return ["pdf", hit.segment === "page" || hit.segment === "page_image" ? hit.loc : 1];
  return null;
}

const ICONS = {
  chevron: '<svg class="chevron" width="12" height="12" viewBox="0 0 24 24"><path d="M9 5.5 L15.5 12 L9 18.5"/></svg>',
  play: '<svg viewBox="0 0 24 24"><path d="M7.5 5.5 L18 12 L7.5 18.5 Z"/></svg>',
  pause: '<svg viewBox="0 0 24 24"><path d="M8.5 5.5 V18.5 M15.5 5.5 V18.5"/></svg>',
  found: '<svg viewBox="0 0 24 24"><circle cx="10.5" cy="10.5" r="6.25"/><path d="M15.25 15.25 L20 20 M10.5 8 V13 M8 10.5 H13"/></svg>',
  words: '<svg viewBox="0 0 24 24"><path d="M3.5 18 L8.5 5.5 L13.5 18 M5.4 13.5 H11.6 M15.5 11.5 C16.4 10.3 19.8 10 20 12.5 V18 M20 14.5 C17 14 15 15 15.4 16.8 C15.9 18.6 19.2 18.2 20 16"/></svg>',
  doc: '<svg viewBox="0 0 24 24"><path d="M7 3.5 H14 L18.5 8 V20.5 H7 Z M14 3.5 V8 H18.5 M9.75 12 H15.75 M9.75 15 H15.75 M9.75 18 H13"/></svg>',
  pdf: '<svg viewBox="0 0 24 24"><path d="M7 3.5 H14 L18.5 8 V20.5 H7 Z M14 3.5 V8 H18.5 M9.75 13 H15.75 M9.75 16 H14"/></svg>',
  code: '<svg viewBox="0 0 24 24"><path d="M9 7 L4 12 L9 17 M15 7 L20 12 L15 17"/></svg>',
  audio: '<svg viewBox="0 0 24 24"><path d="M3 12 H4.5 M7 8.5 V15.5 M10 5.5 V18.5 M13 9 V15 M16 6.5 V17.5 M19 10 V14 M21.5 12 H21"/></svg>',
  video: '<svg viewBox="0 0 24 24"><rect x="3.5" y="6.5" width="11.5" height="11" rx="2"/><path d="M15 10 L20.5 7 V17 L15 14"/></svg>',
  image: '<svg viewBox="0 0 24 24"><rect x="3.5" y="5" width="17" height="14" rx="2.5"/><path d="M3.5 16 L9 11 L13 15 L16 12 L20.5 16.5"/><circle cx="15.5" cy="9" r="1.25"/></svg>',
  screenshot: '<svg viewBox="0 0 24 24"><path d="M4 8.5 V5.5 A1.5 1.5 0 0 1 5.5 4 H8.5 M15.5 4 H18.5 A1.5 1.5 0 0 1 20 5.5 V8.5 M20 15.5 V18.5 A1.5 1.5 0 0 1 18.5 20 H15.5 M8.5 20 H5.5 A1.5 1.5 0 0 1 4 18.5 V15.5"/><circle cx="12" cy="12" r="3"/></svg>',
};
