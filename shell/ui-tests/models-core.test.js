// Run: node --test shell/ui-tests/   (no dependencies)
// Settings → Models: the words for each state, what a switch brings along, and that the page is wired to the shell's commands.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const core = require("../ui/models-core.js");

const UI = path.join(__dirname, "..", "ui");
const HTML = fs.readFileSync(path.join(UI, "settings.html"), "utf8");
const JS = fs.readFileSync(path.join(UI, "settings.js"), "utf8");
const CSS = fs.readFileSync(path.join(UI, "settings.css"), "utf8");

const item = (over = {}) => ({ id: "text", title: "Find text by meaning", size: "310 MB", total: 309855456, on: true, present: true, state: "ready", bytes: 0, ...over });
const list = () => [
  item(),
  item({ id: "media", title: "Find photos and scanned pages", size: "555 MB", needsId: "text", on: false, present: false, state: "none" }),
  item({ id: "purpose", title: "Summaries and document descriptions", size: "1.3 GB", needsId: "text", on: false, present: false, state: "none" }),
];

test("each state has a line, and only a stopped or failed download offers another try", () => {
  assert.equal(core.modelStatus(item({ state: "downloading", bytes: 154927728 })).text, "Downloading… 50%");
  assert.equal(core.modelStatus(item({ state: "downloading", bytes: 309855456 })).text, "Downloading… 99%", "never 100% before it is checked");
  assert.match(core.modelStatus(item({ state: "downloading", bytes: 10, problem: "no network" })).text, /\(no network; trying again\)/);
  assert.match(core.modelStatus(item({ state: "queued" })).text, /Waiting for the other download/);
  assert.deepEqual(core.modelStatus(item({ state: "failed", why: "disk full" })), { text: "Couldn't be downloaded: disk full", retry: true, tone: "problem" });
  assert.equal(core.modelStatus(item({ state: "none", on: true })).retry, true);
  assert.equal(core.modelStatus(item({ state: "none", on: false })).retry, false);
  assert.equal(core.modelStatus(item({ state: "ready" })).text, "Ready");
});

test("a model that is switched off and still on disk says what it takes and that nothing was deleted", () => {
  const status = core.modelStatus(item({ on: false, state: "ready" }));
  assert.match(status.text, /Downloaded, switched off\. Using 310 MB of disk space\./);
});

test("one that is not downloaded says what switching it on costs", () => {
  assert.equal(core.modelStatus(item({ state: "none", on: false, present: false, size: "555 MB" })).text, "Not downloaded. Switching it on downloads 555 MB.");
});

test("switching a model on says what it brings along, with the size, and nothing when that is on already", () => {
  const items = list();
  assert.equal(core.alsoTurnsOn(items[1], items), "");
  items[0].on = false;
  assert.equal(core.alsoTurnsOn(items[1], items), "Also turns on “Find text by meaning” (310 MB).");
  assert.equal(core.alsoTurnsOn(items[0], items), "", "the text half needs nothing");
});

test("switching the text half off names what stops with it", () => {
  const items = list();
  items[1].on = true;
  assert.deepEqual(core.alsoTurnsOff(items[0], items), ["Find photos and scanned pages"]);
  items[1].on = false;
  assert.deepEqual(core.alsoTurnsOff(items[0], items), []);
});

test("deleting asks first, with the space it gives back", () => {
  assert.equal(core.deleteQuestion(item({ size: "1.3 GB", title: "Summaries and document descriptions" })),
    "Delete “Summaries and document descriptions”? This frees 1.3 GB. Switching it on again downloads it again.");
});

test("what is left out is the shell's note, and empty when nothing is", () => {
  assert.equal(core.leftOutNote([]), "");
  assert.equal(core.leftOutNote(undefined), "");
  assert.equal(core.leftOutNote([{ note: "Not indexed: pictures. They need “Find photos and scanned pages”." }]),
    "Not indexed: pictures. They need “Find photos and scanned pages”.");
});

test("the summary says where the choices leave search", () => {
  assert.match(core.modelsSummary({ items: [] }), /found by the words/);
  assert.match(core.modelsSummary({ items: [item()] }), /Pictures, sound and video aren't read/);
  assert.match(core.modelsSummary({ items: [item(), item({ id: "media" })] }), /photos and scanned pages/);
});

// MARK: The page

test("the Models tab is there, between Code and Storage, and its script loads before settings.js", () => {
  const tabs = HTML.slice(HTML.indexOf('id="tabs"'), HTML.indexOf("</nav>"));
  assert.ok(tabs.indexOf('data-tab="code"') < tabs.indexOf('data-tab="models"') && tabs.indexOf('data-tab="models"') < tabs.indexOf('data-tab="storage"'));
  assert.match(HTML, /<section class="tab" id="models" role="tabpanel" hidden>/);
  assert.ok(HTML.indexOf('src="models-core.js"') > 0 && HTML.indexOf('src="models-core.js"') < HTML.indexOf('src="settings.js"'));
});

test("the tab has a place for the rows, the summary and what is left out", () => {
  const tab = HTML.slice(HTML.indexOf('id="models"'), HTML.indexOf('id="storage"'));
  for (const id of ["models-summary", "model-rows", "models-left", "models-problem"]) assert.match(tab, new RegExp(`id="${id}"`));
});

test("the page asks the shell for the list and listens for it to change", () => {
  assert.match(JS, /invoke\("models_info"\)/);
  assert.match(JS, /tauri\.event\.listen\("models"/);
});

test("a switch saves through set_model with the id, and reverts and says why when that fails", () => {
  assert.match(JS, /invoke\("set_model", \{ id: item\.id, on: box\.checked \}\)/);
  assert.match(JS, /box\.checked = !box\.checked;\s*\n\s*fail\(error\);/);
});

test("deleting is a button of its own, asks first in the row, and only the second button calls delete_model", () => {
  assert.match(JS, /remove\.onclick = \(\) => \{ deleting = item\.id; renderModels\(\); \};/, "the first button only asks");
  assert.match(JS, /element\("p", "", deleteQuestion\(item\)\)/);
  assert.match(JS, /invoke\("delete_model", \{ id: item\.id \}\)/);
  const asks = JS.indexOf("deleting = item.id");
  const question = JS.indexOf("deleteQuestion(item)");
  const call = JS.indexOf('invoke("delete_model"');
  assert.ok(asks < question && question < call, "the question comes before the call");
  assert.equal(JS.split('invoke("delete_model"').length - 1, 1, "one call, behind the confirmation");
});

test("a model that is on has no delete button", () => {
  assert.match(JS, /if \(item\.canDelete && deleting !== item\.id\)/);
});

test("turning a model off tells the person what stops with it before it happens", () => {
  assert.match(JS, /alsoTurnsOff\(item, info\.models\.items\)/);
});

test("a download that failed can be tried again through retry_model", () => {
  assert.match(JS, /invoke\("retry_model", \{ id: item\.id \}\)/);
});

test("the Storage tab no longer names one model and one size, and the privacy note says downloads are optional", () => {
  assert.doesNotMatch(HTML, /865 MB/);
  assert.doesNotMatch(HTML, /only to download its model, once/);
  assert.match(HTML, /only to download the models you choose/);
});

test("the rows have styles", () => {
  for (const selector of [".model-row", ".model-status", ".model-actions"]) assert.ok(CSS.includes(selector), selector);
});

test("a description switch that is on while the descriptions' model is off says it is waiting, and can switch the model on", () => {
  assert.match(JS, /switched off in Models/);
  assert.match(JS, /label: "Switch on"/);
  assert.match(JS, /line\.label \|\| "Try again"/);
});
