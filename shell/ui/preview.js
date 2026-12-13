// The preview of a text file in the window's side pane, the big preview and the panel: the shell reads the file and
// colors it (`preview_text`), this draws it. The whole file with line numbers, the lines that matched lit and the one the
// result opens at strongest, scrolled to it; the query's words marked; Markdown laid out, with Source and Rendered; JSON and
// minified CSS with a Format toggle. File content only ever goes into the page through textContent: never innerHTML.
// preview-core.js has the parts that need no page.
"use strict";

const FIRST_BUILD = 160;   // lines built at once, around the one in focus: the rest follows in steps
const BUILD_STEP = 500;
const MARKDOWN_DEPTH = 40; // deeper nodes are shown as their text
let showRendered = true;   // Markdown: Rendered (true) or Source, kept while the app is open
let previewGeneration = 0; // counts the previews this page asked for: a reply that is not the newest's is dropped

/// The preview on screen is going away (another result, the big preview closing): the shell stops coloring for it.
function cancelPreviews() {
  previewGeneration += 1;
  invoke("preview_cancel").catch(() => {});
}

/// A result's file, as a view that replaces itself with `fallback()` (the stretch the index stored) when the shell
/// can't read the file (outside the folders, gone, not text, past what it reads and the match further in).
/// `options`: big (the large preview), noCopy (no Copy Path in the head), theme ("light" or "dark" instead of the system's: for the static demo).
function richPreview(hit, query, fallback, options = {}) {
  const host = element("div", "pv" + (options.big ? " big" : ""));
  if (options.theme) host.dataset.theme = options.theme;   // the static demo shows light and dark together
  host.append(element("div", "pv-loading"));
  const view = {
    hit,
    pattern: wordPattern([...foundWords(hit.excerpt), ...queryWords(query || "")]),
    format: false,
    rendered: showRendered,
    preview: null,
    noCopy: Boolean(options.noCopy),   // the page has Copy Path of its own (the window's toolbar)
  };
  const failed = () => { if (host.isConnected) host.replaceWith(fallback()); };
  const load = () => {
    const generation = previewGeneration += 1;
    return invoke("preview_text", { path: hit.path, around: aroundLine(hit), format: view.format })
      .then((preview) => {
        if (!host.isConnected) return;
        if (!coversMatch(preview, hit, view.pattern)) throw new Error("the match is past what was read");
        // Format was asked for and the shell couldn't lay it out (not valid, or too big): said, not silent.
        view.formatFailed = view.format && !preview.formatted && Boolean(preview.can_format || preview.language);
        if (view.formatFailed) view.format = false;
        view.preview = preview;
        draw(host, view, load);
        colorTheRest(host, view, preview, generation);
      });
  };
  load().catch(failed);
  return host;
}

/// The first reply colored only what fitted in its time. Once, this asks for the colors of the whole thing (the shell takes
/// longer, one coloring at a time, and stops if another result is chosen), and swaps them in where they are: the scroll
/// position and a selection stay. When that doesn't finish either, "colors stopped early" stays.
function colorTheRest(host, view, preview, generation) {
  if (preview.highlighted) return;
  const { hit } = view;
  // The shell numbered the first reply (`ticket`) and cancels the coloring for this one if the window asks for another.
  invoke("preview_text", { path: hit.path, around: aroundLine(hit), format: view.format, full: true, ticket: preview.ticket })
    .then((full) => {
      if (!host.isConnected || view.preview !== preview || generation !== previewGeneration) return;
      if (full.first !== preview.first || full.total_lines !== preview.total_lines || full.lines.length !== preview.lines.length) return;
      swapColors(host, view, preview, full);
    })
    .catch(() => {});   // cancelled (another result) or failed: what is shown stays
}

function swapColors(host, view, preview, full) {
  const body = host.querySelector(".pv-lines, .pv-md");
  const [top, left] = body ? [body.scrollTop, body.scrollLeft] : [0, 0];
  preview.lines = full.lines;
  if (full.markdown) preview.markdown = full.markdown;
  preview.highlighted = full.highlighted;
  if (body && body.classList.contains("pv-lines")) {
    const codes = [...body.querySelectorAll(".pv-code")];
    keepSelection(codes, () => {
      for (const code of codes) fillCode(code, preview.lines[code.parentElement.pvLine - preview.first], view);
    });
  } else if (body) {
    const wanted = blocksOf(preview.markdown);
    const codes = [...body.querySelectorAll("pre:not(.pv-raw) > code")];
    if (wanted.length === codes.length) {
      keepSelection(codes, () => codes.forEach((code, at) => fillBlock(code, wanted[at], view)));
    }
  }
  if (body) { body.scrollTop = top; body.scrollLeft = left; }
  const note = host.querySelector(".pv-note");
  const text = noteOf(preview);
  if (note && text) note.textContent = text;
  else if (note) note.remove();
}

/// The code blocks of a Markdown tree, in the order the page builds them.
function blocksOf(nodes, found = []) {
  for (const node of nodes || []) {
    if (typeof node === "string" || Array.isArray(node)) continue;
    if (node.t === "pre") found.push(node);
    else blocksOf(node.c, found);
  }
  return found;
}

/// Runs `change`, which rebuilds the insides of `codes`, and puts a selection that began or ended in one of them back at the
/// same characters.
function keepSelection(codes, change) {
  const selection = getSelection();
  const range = selection && selection.rangeCount && !selection.isCollapsed ? selection.getRangeAt(0) : null;
  const point = (node, offset) => {
    const element = node.nodeType === 1 ? node : node.parentElement;
    const code = element && codes.find((one) => one.contains(element));
    if (!code) return { node, offset };
    const before = document.createRange();
    before.selectNodeContents(code);
    before.setEnd(node, offset);
    return { code, at: before.toString().length };
  };
  const start = range && point(range.startContainer, range.startOffset);
  const end = range && point(range.endContainer, range.endOffset);
  change();
  if (!range) return;
  const back = (saved) => {
    if (!saved.code) return saved;
    const texts = [];
    const walker = document.createTreeWalker(saved.code, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) texts.push(walker.currentNode);
    const found = pieceAt(texts.map((text) => text.length), saved.at);
    return found ? { node: texts[found.index], offset: found.offset } : { node: saved.code, offset: 0 };
  };
  const [from, to] = [back(start), back(end)];
  const restored = document.createRange();
  restored.setStart(from.node, from.offset);
  restored.setEnd(to.node, to.offset);
  selection.removeAllRanges();
  selection.addRange(restored);
}

function draw(host, view, load) {
  const { preview, hit } = view;
  const head = element("div", "pv-head");
  head.append(element("span", "pv-lang", preview.language), element("span", "pv-count", linesLabel(preview.total_lines)));
  const note = noteOf(preview);
  if (note) head.append(element("span", "pv-note", note));
  if (view.formatFailed) head.append(element("span", "pv-note", "can't be laid out"));
  head.append(element("span", "pv-spacer"));
  if (preview.can_format) {
    const format = element("button", "pv-btn", "Format");
    format.title = "Lay it out for reading. The file is not changed.";
    format.setAttribute("aria-pressed", String(preview.formatted));
    format.onclick = () => {
      view.format = !preview.formatted;
      view.formatFailed = false;
      load().catch(() => {
        view.format = preview.formatted;
        view.formatFailed = true;   // the file couldn't be read again: the view stays as it was, and says so
        draw(host, view, load);
      });
    };
    head.append(format);
  }
  if (preview.markdown) {
    const pair = element("span", "pv-seg");
    for (const [title, rendered] of [["Source", false], ["Rendered", true]]) {
      const button = element("button", "", title);
      button.setAttribute("aria-pressed", String(view.rendered === rendered));
      button.onclick = () => {
        view.rendered = showRendered = rendered;
        draw(host, view, load);
      };
      pair.append(button);
    }
    head.append(pair);
  }
  if (!view.noCopy) head.append(copyPathButton(hit.path));
  const body = preview.markdown && view.rendered ? markdownView(preview.markdown, view) : linesView(preview, view);
  host.replaceChildren(head, body);
  body.pvReady?.();
}

/// "first 512 KB", "lines 1,001–6,000", "colors stopped early".
function noteOf(preview) {
  const notes = [];
  if (preview.truncated) notes.push("first 512 KB");
  else if (preview.lines.length < preview.total_lines) {
    notes.push(`lines ${preview.first.toLocaleString("en-US")}–${(preview.first + preview.lines.length - 1).toLocaleString("en-US")}`);
  }
  if (!preview.highlighted) notes.push("colors stopped early");
  return notes.join(" · ");
}

function copyPathButton(path) {
  const button = element("button", "pv-btn", "Copy Path");
  button.title = path;
  button.onmousedown = (event) => event.preventDefault();
  button.onclick = () => {
    navigator.clipboard.writeText(path).then(() => {
      button.textContent = "Copied";
      setTimeout(() => { button.textContent = "Copy Path"; }, 1200);
    }).catch(() => {});
  };
  return button;
}

// MARK: Lines

/// One line: its number, its tokens in their classes, the query's words marked.
function lineRow(number, line, view, width, lit) {
  const matched = lit && number >= lit.from && number <= lit.to;
  const row = element("div", "pv-line" + (matched ? " lit" : "") + (lit && number === lit.focus ? " focus" : ""));
  const label = element("span", "pv-number", String(number));
  label.style.minWidth = `${width}ch`;
  const code = element("span", "pv-code");
  fillCode(code, line, view);
  row.pvLine = number;
  row.append(label, code);
  return row;
}

/// `line` (a string, or `[class, text]` pairs) into `code`, a span per token, the query's words marked.
function fillCode(code, line, view) {
  const parts = segments(line, markRanges(textOf(line), view.pattern));
  code.replaceChildren(...parts.map((part) => element("span", `t-${CLASS_NAMES[part.cls] || "plain"}${part.mark ? " m" : ""}`, part.text)));
}

/// The whole file's lines, the part around the focus first and the rest in steps, so that 5,000 lines open without a stall.
function linesView(preview, view) {
  const box = element("div", "pv-lines");
  const { first } = preview;
  const lines = preview.lines;
  const lit = litRange(view.hit);
  const width = String(first + lines.length).length;
  let focus = lit ? lit.focus - first : firstMarked(lines, view.pattern);
  if (focus < 0 || focus >= lines.length) focus = lit ? Math.max(0, Math.min(lines.length - 1, lit.from - first)) : 0;
  const build = (from, to) => {
    const rows = document.createDocumentFragment();
    for (let at = from; at < to; at += 1) rows.append(lineRow(first + at, preview.lines[at], view, width, lit));
    return rows;
  };
  const order = buildOrder(lines.length, focus, BUILD_STEP, FIRST_BUILD);
  let [low, high] = order[0];
  box.append(build(low, high));
  box.pvReady = () => {
    const row = box.children[focus - low];
    // The focus a third of the way down, with the lines above it for context.
    if (row && (lit || view.pattern)) box.scrollTop = Math.max(0, row.offsetTop - box.clientHeight / 3);
    let next = 1;
    const step = () => {
      if (!box.isConnected || next >= order.length) return;
      const [from, to] = order[next];
      next += 1;
      if (from >= high) {
        box.append(build(from, to));
        high = to;
      } else {
        // Above what is there: the rows are added and the scroll position moved down by what they take.
        const before = box.scrollHeight;
        box.prepend(build(from, to));
        box.scrollTop += box.scrollHeight - before;
        low = from;
      }
      setTimeout(step, 0);
    };
    setTimeout(step, 0);
  };
  return box;
}

// MARK: Markdown

/// Text into `parent` as text nodes, the query's words in `.m` spans.
function appendMarked(parent, text, pattern) {
  const ranges = markRanges(text, pattern);
  if (!ranges.length) {
    parent.append(document.createTextNode(text));
    return;
  }
  for (const part of segments(text, ranges)) {
    if (part.mark) parent.append(element("span", "m", part.text));
    else parent.append(document.createTextNode(part.text));
  }
}

function plainText(node) {
  if (typeof node === "string") return node;
  if (Array.isArray(node)) return node[1];
  return (node.c || []).map(plainText).join("");
}

function openLink(url) {
  if (allowedHref(url)) invoke("open_link", { url }).catch(() => {});
}

const MARKDOWN_ELEMENTS = {
  p: "p", blockquote: "blockquote", ul: "ul", ol: "ol", li: "li", em: "em", strong: "strong", del: "del", hr: "hr", br: "br",
  table: "table", thead: "thead", tbody: "tbody", tr: "tr", th: "th", td: "td",
};

/// The shell's tree as nodes: only the elements listed here are made, from createElement, and an unknown one shows its
/// children. Raw HTML in the file is text. A link is shown; a click on one the shell allowed goes to the opener. An image
/// is its description: nothing is loaded.
function markdownNode(node, parent, view, depth) {
  if (typeof node === "string") return appendMarked(parent, node, view.pattern);
  if (Array.isArray(node)) return appendMarked(parent, node[1], view.pattern);
  if (depth > MARKDOWN_DEPTH) return appendMarked(parent, plainText(node), view.pattern);
  const children = (into) => { for (const child of node.c || []) markdownNode(child, into, view, depth + 1); };
  switch (node.t) {
    case "h": {
      const heading = element(`h${Math.max(1, Math.min(6, Number(node.n) || 1))}`);
      children(heading);
      return parent.append(heading);
    }
    case "pre": {
      const pre = element("pre"), code = element("code");
      fillBlock(code, node, view);
      if (node.lang) pre.title = node.lang;
      pre.append(code);
      return parent.append(pre);
    }
    case "code": {
      const code = element("code");
      appendMarked(code, plainText(node), view.pattern);
      return parent.append(code);
    }
    case "html": {
      const raw = element(node.block ? "pre" : "span", "pv-raw");
      raw.textContent = plainText(node);
      return parent.append(raw);
    }
    case "a": {
      const link = element("a", node.href ? "pv-link" : "pv-dead");
      if (node.href && allowedHref(node.href)) {
        link.title = node.href;
        link.tabIndex = 0;
        link.setAttribute("role", "link");
        link.onclick = (event) => { event.preventDefault(); openLink(node.href); };
        link.onkeydown = (event) => { if (event.key === "Enter") openLink(node.href); };
      } else if (node.title) {
        link.title = `Not opened from here: ${node.title}`;
      }
      children(link);
      return parent.append(link);
    }
    case "img": {
      const alt = plainText(node);
      return parent.append(element("span", "pv-image", alt ? `Image: ${alt}` : "Image"));
    }
    case "li": {
      const item = element("li");
      if (node.checked != null) {
        const box = element("input");
        box.type = "checkbox";
        box.checked = Boolean(node.checked);
        box.disabled = true;
        item.className = "pv-task";   // the checkbox is its bullet
        item.append(box);
      }
      children(item);
      return parent.append(item);
    }
    case "ol": {
      const list = element("ol");
      if (Number(node.n) > 1) list.start = Number(node.n);
      children(list);
      return parent.append(list);
    }
    default: {
      const tag = MARKDOWN_ELEMENTS[node.t];
      if (!tag) return children(parent);
      const made = element(tag);
      children(made);
      return parent.append(made);
    }
  }
}

/// A code block's text into `code`: in token spans when the shell colored it, else as it is, the query's words marked.
function fillBlock(code, node, view) {
  const children = node.c || [];
  if (children.some(Array.isArray)) {
    fillCode(code, children.map((child) => (Array.isArray(child) ? child : [0, plainText(child)])), view);
  } else {
    code.replaceChildren();
    appendMarked(code, plainText(node), view.pattern);
  }
}

function markdownView(tree, view) {
  const box = element("div", "pv-md");
  box.style.position = "relative";
  for (const node of tree) markdownNode(node, box, view, 0);
  box.pvReady = () => {
    const found = box.querySelector(".m");
    if (found) box.scrollTop = Math.max(0, found.offsetTop - box.clientHeight / 3);
  };
  return box;
}
