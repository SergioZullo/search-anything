// Run: node --test shell/ui-tests/   (no dependencies)
// The window's divider (window.js), run in node against a stubbed page: what a drag, a key and a reset send to the
// shell, and that the divider keeps its keys from the window's own handler.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const UI = path.join(__dirname, "../ui");

/// A stand-in for any element: plain fields for what the page reads, a no-op for every method it calls.
function node(extra = {}) {
  const own = {
    hidden: false, children: [], style: { setProperty() {}, getPropertyValue: () => "" }, dataset: {}, value: "", _text: "", attrs: {},
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
    getBoundingClientRect: () => ({ left: 0, right: 1400, width: 1400, top: 0, bottom: 600, height: 600 }),
    setAttribute(name, value) { this.attrs[name] = value; },
    getAttribute(name) { return this.attrs[name]; },
    append(...kids) { this.children.push(...kids); },
    replaceChildren(...kids) { this.children = kids; },
    setPointerCapture() {},
    set textContent(value) { this._text = value; },
    get textContent() { return this._text; },
    ...extra,
  };
  return new Proxy(own, {
    get(target, name) {
      if (name in target) return target[name];
      if (typeof name === "symbol" || name === "then") return undefined;
      return () => node();   // any other method: does nothing, answers a stand-in
    },
    set(target, name, value) { target[name] = value; return true; },
  });
}

/// Loads the window's scripts against the stub. `answer(command, args)` is the shell.
async function load({ info = {} } = {}) {
  const els = {};
  const timers = [];
  let now = 0;
  const calls = [];
  const listeners = { document: {}, window: {} };
  const resolvers = [];   // set_preview_width calls the test holds back
  const invoke = (command, args) => {
    calls.push([command, JSON.parse(JSON.stringify(args ?? null))]);
    if (command === "window_info") return Promise.resolve({ folders: [], state: {}, hasCode: false, previewWidth: null, ...info });
    if (command === "set_preview_width" && invoke.hold) return new Promise((resolve) => resolvers.push(resolve));
    return Promise.resolve(null);
  };
  const context = {
    navigator: { platform: "MacIntel" }, location: { search: "" }, URLSearchParams, console, Promise, JSON, Math, Set, Map,
    innerWidth: 1400, innerHeight: 800, devicePixelRatio: 1,
    document: {
      getElementById: (id) => (els[id] ??= node()),
      querySelector: () => (els[".split"] ??= node()),
      createElement: () => node(),
      createDocumentFragment: () => node(),
      body: node(),
      addEventListener: (name, fn) => { listeners.document[name] = fn; },
      activeElement: null,
    },
    getSelection: () => null,
    IntersectionObserver: class { observe() {} unobserve() {} disconnect() {} },
    ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
    setTimeout: (fn, ms) => { timers.push({ fn, at: now + (ms || 0), id: timers.length + 1 }); return timers.length; },
    clearTimeout: (id) => { const found = timers.find((timer) => timer.id === id); if (found) found.fn = null; },
    setInterval() {},
    addEventListener: (name, fn) => { listeners.window[name] = fn; },
  };
  context.window = context;
  context.__TAURI__ = { core: { invoke, convertFileSrc: (file) => file }, event: { listen() {} }, path: { homeDir: () => Promise.resolve("/Users/a") } };
  vm.createContext(context);
  for (const file of ["results.js", "split-core.js", "preview-core.js", "preview.js", "openwith.js", "window.js"]) {
    vm.runInContext(fs.readFileSync(path.join(UI, file), "utf8").replace(/if \(typeof module[\s\S]*$/, ""), context);
  }
  const settle = async () => { for (let i = 0; i < 10; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
  const advance = async (ms) => {
    now += ms;
    for (const timer of timers.filter((one) => one.fn && one.at <= now)) { const fn = timer.fn; timer.fn = null; fn(); }
    await settle();
  };
  await settle();
  const key = (target, k, extra = {}) => {
    const event = { key: k, shiftKey: false, metaKey: false, ctrlKey: false, altKey: false, isComposing: false, stopped: false, prevented: false,
      preventDefault() { this.prevented = true; }, stopPropagation() { this.stopped = true; }, ...extra };
    target.onkeydown(event);
    if (!event.stopped) listeners.document.keydown?.(event);   // it bubbles to the window's handler unless the divider stops it
    return event;
  };
  const saves = () => calls.filter(([command]) => command === "set_preview_width").map(([, args]) => args.width);
  return { els, calls, saves, advance, settle, key, splitter: els.splitter, invoke, resolvers, listeners, context };
}

test("the divider's keys step the width and the save comes after a pause", async () => {
  const page = await load();
  page.key(page.splitter, "ArrowLeft");
  page.key(page.splitter, "ArrowLeft");
  assert.deepEqual(page.saves(), [], "nothing is sent while the keys are still going");
  await page.advance(300);
  assert.equal(page.saves().length, 1, "one save for two steps");
  assert.equal(page.saves()[0], 588 + 32, "the default at 1400 is 588 and each step adds 16");
});

test("the end of a drag saves at once, not after a pause", async () => {
  const page = await load();
  page.splitter.onpointerdown({ button: 0, preventDefault() {}, pointerId: 1 });
  page.splitter.onpointermove({ clientX: 900 });
  assert.deepEqual(page.saves(), []);
  page.splitter.onpointerup({});
  await page.settle();
  assert.deepEqual(page.saves(), [500], "the right edge is at 1400 and the pointer at 900");
});

test("a reset after a step that is waiting leaves null and the step is never sent", async () => {
  const page = await load();
  page.key(page.splitter, "ArrowLeft");
  page.key(page.splitter, "Enter");
  await page.advance(1000);
  assert.deepEqual(page.saves(), [null]);
});

test("a reset after a drag's save that is still on its way is sent after it, and is the last word", async () => {
  const page = await load();
  page.invoke.hold = true;   // the shell is slow to answer set_preview_width
  page.splitter.onpointerdown({ button: 0, preventDefault() {}, pointerId: 1 });
  page.splitter.onpointermove({ clientX: 900 });
  page.splitter.onpointerup({});
  await page.settle();
  page.splitter.ondblclick();
  page.resolvers.splice(0).forEach((resolve) => resolve());
  await page.settle();
  page.resolvers.splice(0).forEach((resolve) => resolve());
  await page.settle();
  assert.equal(page.saves().at(-1), null, "the last thing the shell hears is the reset");
});

test("the page going away sends a width that is still waiting", async () => {
  const page = await load();
  page.key(page.splitter, "ArrowLeft");
  assert.deepEqual(page.saves(), []);
  page.listeners.window.pagehide();
  await page.settle();
  assert.equal(page.saves().length, 1);
});

test("Space, ↑ and ↓ on the divider are kept from the window's keys", async () => {
  const page = await load();
  for (const k of [" ", "ArrowUp", "ArrowDown"]) {
    const event = page.key(page.splitter, k);
    assert.equal(event.stopped, true, `${k} stops at the divider`);
    assert.equal(event.prevented, true, `${k} is not left to the page's default`);
  }
});

test("a key that is not the divider's goes on to the window", async () => {
  const page = await load();
  const event = page.key(page.splitter, "a");
  assert.equal(event.stopped, false);
});
