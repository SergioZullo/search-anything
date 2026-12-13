// Run: node --test shell/ui-tests/   (no dependencies)
// results.js is a page script (it reads window.__TAURI__ as it loads), so this runs it in a sandbox with a stub
// Tauri object and takes out the render cache it keeps.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const SOURCE = fs.readFileSync(path.join(__dirname, "..", "ui", "results.js"), "utf8");

/// A fresh copy of results.js. `reply(request)` decides what the helper answers for each render request.
function load(reply = () => Promise.resolve({ image: "jpeg" })) {
  const calls = [];
  const sandbox = {
    navigator: { platform: "MacIntel" },
    window: {
      __TAURI__: {
        core: {
          invoke: (command, args) => { calls.push(args.request); return reply(args.request); },
          convertFileSrc: (file) => file,
        },
        path: { homeDir: () => Promise.resolve("/Users/a") },
      },
    },
  };
  const { rendered, renders, RENDER_LIMIT, renderOf, reasonOf, placeOf, placeToOpen } = vm.runInNewContext(
    `${SOURCE}\n({ rendered, renders, RENDER_LIMIT, renderOf, reasonOf, placeOf, placeToOpen });`, sandbox);
  return { rendered, renders, RENDER_LIMIT, renderOf, reasonOf, placeOf, placeToOpen, calls };
}

test("a render that fails is asked for again on the next request", async () => {
  let fail = true;
  const env = load(() => (fail ? Promise.reject(new Error("helper busy")) : Promise.resolve({ image: "jpeg" })));
  await assert.rejects(env.rendered("/a.png", "image", null, 300), /helper busy/);
  assert.equal(env.renders.size, 0, "the failed render is dropped from the cache");
  fail = false;
  assert.equal(await env.rendered("/a.png", "image", null, 300), "jpeg");
  assert.equal(env.calls.length, 2, "the second request asked the helper again");
});

test("the cache never holds more than 256 renders", () => {
  const env = load();
  assert.equal(env.RENDER_LIMIT, 256);
  for (let i = 0; i < 300; i += 1) {
    env.rendered(`/p/${i}.png`, "image", null, 300);
    assert.ok(env.renders.size <= 256, `size ${env.renders.size} after ${i + 1} renders`);
  }
  assert.equal(env.renders.size, 256);
});

test("the oldest render is evicted first, and a hit saves its place", () => {
  const env = load();
  const ask = (i) => env.rendered(`/p/${i}.png`, "image", null, 300);
  for (let i = 0; i < 256; i += 1) ask(i);
  assert.equal(env.calls.length, 256);
  ask(0); // a hit: 0 is now the newest, so 1 is the oldest
  assert.equal(env.calls.length, 256, "the hit did not ask the helper");
  ask(256); // one over the limit: 1 goes, not 0
  assert.equal(env.calls.length, 257);
  ask(0);
  assert.equal(env.calls.length, 257, "0 is still cached");
  ask(1);
  assert.equal(env.calls.length, 258, "1 was evicted and is asked for again");
});

test("a hit on a render that is still in progress does not start a second one", () => {
  const env = load();
  const first = env.rendered("/p/a.png", "pdf", 3, 1024);
  const second = env.rendered("/p/a.png", "pdf", 3, 1024);
  assert.equal(first, second);
  assert.equal(env.calls.length, 1);
});

test("a PDF the engine keeps no pictures of is not asked for again, and its results have no picture to wait for", async () => {
  const env = load(() => Promise.reject("the Rust engine keeps no pictures of pages"));
  const hit = { kind: "pdf", segment: "page", loc: 3, path: "/p/a.pdf" };
  assert.equal(JSON.stringify(env.renderOf(hit)), JSON.stringify(["pdf", 3]));
  await assert.rejects(env.rendered("/p/a.pdf", "pdf", 3, 300));
  await new Promise((done) => setImmediate(done));
  assert.equal(env.renderOf(hit), null, "from now on the passage is shown");
  assert.equal(env.renderOf({ ...hit, path: "/p/other.pdf" })[0], "pdf", "another file is still asked");
  assert.equal(env.calls.length, 1);
});

test("any other failed render leaves the file's picture to be asked for again", async () => {
  const env = load(() => Promise.reject(new Error("helper busy")));
  const hit = { kind: "pdf", segment: "page", loc: 3, path: "/p/a.pdf" };
  await assert.rejects(env.rendered("/p/a.pdf", "pdf", 3, 300));
  await new Promise((done) => setImmediate(done));
  assert.equal(JSON.stringify(env.renderOf(hit)), JSON.stringify(["pdf", 3]));
});

test("a hit on a model's description says so, and shows no place", () => {
  const env = load();
  const hit = { kind: "doc", segment: "description", loc: 1, keyword_rank: 3, vector_rank: 2, z: 2.5 };
  assert.equal(env.placeOf(hit), null, "the description has no page or line to show");
  assert.deepEqual(JSON.parse(JSON.stringify(env.placeToOpen({ ...hit, kind: "pdf" }))), {}, "a PDF opens at its first page");
  assert.equal(env.reasonOf({ ...hit, keyword_rank: null }), "Matches its description");
});
