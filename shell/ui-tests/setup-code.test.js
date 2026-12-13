// Run: node --test shell/ui-tests/   (no dependencies)
// Setup's code folders: the "Add Code Folders…" button, where picked folders go, what Finish applies, and when the
// "Search your code too?" step is skipped.
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const core = require("../ui/folders-core.js");

const html = fs.readFileSync(path.join(__dirname, "../ui/setup.html"), "utf8");
const js = fs.readFileSync(path.join(__dirname, "../ui/setup.js"), "utf8");

const paths = {
  canon: (p) => p.replace(/(.)\/+$/, "$1"),
  same: (a, b) => a === b,
  inside: (p, folder) => p.startsWith(folder + "/"),
  parentOf: (p) => p.slice(0, p.lastIndexOf("/")) || p,
  key: (p) => p,
};
const newList = () => {
  const chosen = [];
  return { rows: [], open: new Set(), chosen, selection: { setSubfolder: (folder, on) => { if (on) chosen.push(folder); } } };
};

test("the folders step has Add Folders… and Add Code Folders… side by side", () => {
  assert.match(html, /<button class="link" id="add-folder">Add Folders…<\/button>/);
  assert.match(html, /<button class="link" id="add-code-folder"[^>]*>Add Code Folders…<\/button>/);
});

test("the folders step says what code folders are for, under the buttons", () => {
  assert.match(html, /Code folders are searched by what the code does: type “code:” in the search panel\./);
});

test("the welcome text says the search model is downloaded once and can be turned off in Models", () => {
  assert.match(html, /search model \(865 MB\)/);
  assert.match(html, /Settings → Models/);
  assert.doesNotMatch(html, /its AI model/);
});

test("setup.js sends the code button's folders to the code list", () => {
  assert.match(js, /\$\("add-code-folder"\)\.addEventListener/);
});

test("folders picked for code are listed and checked in the code list", () => {
  const list = newList();
  core.addPickedFolders(list, ["/Users/a/src/", "/Users/a/work"], paths);
  assert.deepEqual(list.rows, ["/Users/a/src", "/Users/a/work"]);
  assert.deepEqual(list.chosen, ["/Users/a/src", "/Users/a/work"]);
});

test("a subfolder of a listed code folder opens there instead of being listed again", () => {
  const list = newList();
  core.addPickedFolders(list, ["/Users/a/src"], paths);
  core.addPickedFolders(list, ["/Users/a/src/app", "/Users/a/src"], paths);
  assert.deepEqual(list.rows, ["/Users/a/src"]);
  assert.deepEqual([...list.open], ["/Users/a/src"]);
});

test("Finish applies the ordinary folders first, then the code folders", () => {
  const commands = core.folderCommands({ folders: ["/d"], skipped: ["/d/x"], codeFolders: ["/d", "/c"], codeSkipped: ["/c/y"] });
  assert.deepEqual(commands, [
    { command: "apply_setup_folders", args: { folders: ["/d"], skipped: ["/d/x"] } },
    { command: "set_code_folders", args: { folders: ["/d", "/c"], skipped: ["/c/y"] } },
  ]);
});

test("with no code folders, set_code_folders is not called (it would turn code search off)", () => {
  const commands = core.folderCommands({ folders: ["/d"], skipped: [], codeFolders: [], codeSkipped: [] });
  assert.deepEqual(commands.map((c) => c.command), ["apply_setup_folders"]);
});

test("the commands run in order, and a failure stops the rest", async () => {
  const calls = [];
  const invoke = async (command) => { calls.push(command); if (command === "apply_setup_folders") throw new Error("disk full"); };
  const commands = core.folderCommands({ folders: ["/d"], skipped: [], codeFolders: ["/c"], codeSkipped: [] });
  await assert.rejects(core.runCommands(invoke, commands), /disk full/);
  assert.deepEqual(calls, ["apply_setup_folders"]);
});

test("both commands run when none fails", async () => {
  const calls = [];
  const commands = core.folderCommands({ folders: ["/d"], skipped: [], codeFolders: ["/c"], codeSkipped: [] });
  await core.runCommands(async (command) => { calls.push(command); }, commands);
  assert.deepEqual(calls, ["apply_setup_folders", "set_code_folders"]);
});

test("the code step skips folders already added as code, and is skipped when nothing is left", () => {
  const offered = ["/a/one", "/a/two"];
  assert.deepEqual(core.remainingCodeOffers(offered, ["/a/one"], paths), ["/a/two"]);
  assert.deepEqual(core.remainingCodeOffers(offered, ["/a"], paths), []);
});

test("the code step still offers everything when no code folder was added", () => {
  assert.deepEqual(core.remainingCodeOffers(["/a/one"], [], paths), ["/a/one"]);
});

test("the code step keeps the code folders added before it", () => {
  assert.deepEqual(core.codeStepFolders(["/c", "/a/one"], ["/a/one", "/a/two"], paths), ["/c", "/a/one", "/a/two"]);
});

test("an emptied code list is still sent when code folders were saved before", () => {
  const commands = core.folderCommands({ folders: ["/d"], skipped: [], codeFolders: [], codeSkipped: [], codeSaved: true });
  assert.deepEqual(commands.map((c) => c.command), ["apply_setup_folders", "set_code_folders"]);
  assert.deepEqual(commands[1].args, { folders: [], skipped: [] });
});
