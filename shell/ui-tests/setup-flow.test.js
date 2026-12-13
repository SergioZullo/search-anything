// Run: node --test shell/ui-tests/   (no dependencies)
// Setup's real Next and Back handlers, run in node against a stubbed page and a stubbed `invoke`.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const UI = path.join(__dirname, "../ui");

/// Loads setup.js against a stub page. `handlers` answers commands; `info` is what setup_info says.
async function setup({ info = {}, handlers = {} } = {}) {
  const els = {};
  const node = () => ({
    hidden: false, children: [], style: {}, dataset: {}, handlers: {}, scrollTop: 0, disabled: false, _text: "",
    classList: { add() {} },
    addEventListener(name, fn) { this.handlers[name] = fn; },
    append(...kids) { this.children.push(...kids); },
    replaceChildren(...kids) { this.children = kids; },
    closest() { return this; },
    querySelector() { return node(); },
    set textContent(value) { this._text = value; },
    get textContent() { return this._text; },
  });
  const calls = [];
  const invoke = async (command, args) => {
    calls.push([command, JSON.parse(JSON.stringify(args ?? null))]);   // plain objects of this realm
    const handler = handlers[command];
    if (handler) return handler(args);
    if (command === "setup_info") {
      return { offered: [], chosen: [], skipped: [], codeOffered: [], setUp: false, hotkey: "Ctrl+Space",
               model: { state: "ready" }, state: {}, ...info };
    }
    if (command === "estimate") {
      return args.folders.map((folder) => ({ folder, files: { code: 3 }, seconds: 30, bytes: 5000, calibrated: true, subfolders: [] }));
    }
    return null;
  };
  const context = {
    window: { __TAURI__: { event: { listen() {} }, core: { invoke } } },
    document: { getElementById: (id) => (els[id] ??= node()), createElement: () => node() },
    navigator: { platform: "Linux" }, location: { search: "" }, URLSearchParams, console,
    setInterval() {}, setTimeout() {},
  };
  vm.createContext(context);
  for (const file of ["folders-core.js", "setup.js"]) {
    vm.runInContext(fs.readFileSync(path.join(UI, file), "utf8").replace(/if \(typeof module[\s\S]*$/, ""), context);
  }
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  await settle();
  const click = async (id) => { await els[id].handlers.click(); await settle(); };
  // The row at `index` of a list, toggled as a click on it does.
  const toggleRow = async (listId, index) => {
    els[listId].children[index].children[0].onclick({ target: { closest: () => null } });
    await settle();
  };
  const commands = () => calls.filter(([command]) => !["setup_info", "estimate"].includes(command)).map(([c, a]) => [c, a]);
  return { els, calls, click, toggleRow, commands, settle };
}

const PICK = { pick_folders: () => ["/c/code"] };

test("Add Code Folders… opens the picker for code and lists the folder in the code list", async () => {
  const page = await setup({ handlers: PICK });
  await page.click("next");
  await page.click("add-code-folder");
  assert.deepEqual(page.calls.find(([c]) => c === "pick_folders")[1], { code: true });
  assert.equal(page.els["code-folder-list"].children.length, 1);
  assert.equal(page.els["folder-list"].children.length, 1, "only the empty note");
  assert.deepEqual(page.calls.find(([c]) => c === "estimate")[1], { folders: ["/c/code"], code: true });
});

test("the Code folders heading shows only once there is a code folder", async () => {
  const page = await setup({ handlers: PICK });
  await page.click("next");
  assert.equal(page.els["code-folders"].hidden, true);
  await page.click("add-code-folder");
  assert.equal(page.els["code-folders"].hidden, false);
});

test("Next applies the ordinary folders, then the code folders", async () => {
  const page = await setup({ handlers: { ...PICK } });
  await page.click("next");
  await page.click("add-code-folder");
  await page.click("next");
  assert.deepEqual(page.commands().map(([c]) => c), ["pick_folders", "apply_setup_folders", "set_code_folders"]);
  assert.deepEqual(page.commands()[2][1], { folders: ["/c/code"], skipped: [] });
});

test("a failing apply stops before the code folders, shows the error and frees the button", async () => {
  const page = await setup({ handlers: { ...PICK, apply_setup_folders: () => { throw new Error("disk full"); } } });
  await page.click("next");
  await page.click("add-code-folder");
  await page.click("next");
  assert.deepEqual(page.commands().map(([c]) => c), ["pick_folders", "apply_setup_folders"]);
  assert.match(page.els["summary"].textContent, /disk full/);
  assert.equal(page.els["next"].disabled, false);
});

test("a failing code save shows the error and frees the button", async () => {
  const page = await setup({ handlers: { ...PICK, set_code_folders: () => { throw new Error("no room"); } } });
  await page.click("next");
  await page.click("add-code-folder");
  await page.click("next");
  assert.match(page.els["summary"].textContent, /no room/);
  assert.equal(page.els["next"].disabled, false);
});

test("after Back, unchecking every code folder saves the empty list (it turns code off)", async () => {
  const page = await setup({ handlers: PICK });
  await page.click("next");
  await page.click("add-code-folder");
  await page.click("next");           // saved: apply, set_code_folders [/c/code]; now on the shortcut step
  await page.click("back");
  await page.toggleRow("code-folder-list", 0);
  await page.click("next");
  const saves = page.commands().filter(([c]) => c === "set_code_folders");
  assert.deepEqual(saves.map(([, a]) => a.folders), [["/c/code"], []]);
});

test("with no code folder ever saved, an empty code list sends nothing", async () => {
  const page = await setup({ handlers: PICK, info: { chosen: ["/d"] } });
  await page.click("next");
  await page.click("next");
  assert.deepEqual(page.commands().map(([c]) => c), ["apply_setup_folders"]);
});

test("code folders saved by an interrupted setup start in the list, checked", async () => {
  const page = await setup({ info: { saved: { codeChosen: ["/c/old"], codeSkipped: [] } } });
  await page.click("next");
  assert.equal(page.els["code-folder-list"].children.length, 1);
  assert.equal(page.els["code-folders"].hidden, false);
  await page.click("next");
  assert.deepEqual(page.commands().find(([c]) => c === "set_code_folders")[1], { folders: ["/c/old"], skipped: [] });
});

test("the code step saves the folders saved and added before, with the ones it checks", async () => {
  const page = await setup({ handlers: PICK, info: { saved: { codeChosen: ["/c/old"], codeSkipped: [] }, codeOffered: ["/a/one"] } });
  await page.click("next");
  await page.click("add-code-folder");
  await page.click("next");           // folders step applied; now the code step
  await page.toggleRow("code-list", 0);
  await page.click("next");
  const saves = page.commands().filter(([c]) => c === "set_code_folders");
  assert.deepEqual(saves[saves.length - 1][1].folders, ["/c/old", "/c/code", "/a/one"]);
});

test("the code step is passed over when the code folders already hold what it would offer", async () => {
  const page = await setup({ handlers: { pick_folders: () => ["/a"] }, info: { codeOffered: ["/a/one"] } });
  await page.click("next");
  await page.click("add-code-folder");
  await page.click("next");
  assert.equal(page.els["code"].hidden, true);
  assert.equal(page.els["shortcut"].hidden, false);
});

test("the footer's summary counts the code folders when only code was added", async () => {
  const page = await setup({ handlers: PICK });
  await page.click("next");
  await page.click("add-code-folder");
  assert.equal(page.els["next"].disabled, false);
  assert.match(page.els["summary"].textContent, /Code: about 30 s, an index of about 5 KB/);
});
