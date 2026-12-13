// RayDex's Settings window, its tabs after the Mac app's (Sources/DigUpApp/SettingsWindow.swift). General: opening at
// login, centering the search panel where the desktop places windows itself (it costs memory, so it's a choice), where
// the shortcut lives, and updates. Folders: how indexing goes (with Pause), each folder searched and how far along it is, the
// folders and file types skipped, the set hours, and Computer use (speed, memory, threads, when indexing waits). Filters: the
// ignore list, what code folders leave out, the code file types they read, and a preview of the count (filters-core.js).
// Code: code search's folders (added in setup's folder list for code),
// the editor its results open in, turning it off. Storage: the model, the index, privacy.
"use strict";

const tauri = window.__TAURI__;
const invoke = (command, args) => tauri.core.invoke(command, args);
const ask = (request) => invoke("ask", { request });
const isWindows = /Win/.test(navigator.platform);
const $ = (id) => document.getElementById(id);

const notes = {
  gnome: "RayDex added it to GNOME's keyboard shortcuts. To change it: Settings → Keyboard → View and Customize " +
    "Shortcuts → Custom Shortcuts.",
  kde: "RayDex added it to KDE's shortcuts. To change it: System Settings → Shortcuts → RayDex.",
  by_hand: "This desktop doesn't let apps set their own shortcuts. To open the panel with one, add a shortcut in its " +
    "keyboard settings that runs:",
};

let info = {};
let summaries = null;        // what's indexed under each folder (search-service's summaries)
let removing = null;         // the folder whose removal is being confirmed
let access = new Map();      // folder → the shell's look at it (folders_access): readable, refused, missing
let codeSummaries = null;    // what's indexed under each code folder
let removingCode = null;     // the code folder whose removal is being confirmed
let deleting = null;         // the model whose file's deletion is being confirmed

// MARK: Tabs

function showTab(name) {
  for (const button of document.querySelectorAll("#tabs button")) {
    button.setAttribute("aria-selected", String(button.dataset.tab === name));
  }
  for (const tab of document.querySelectorAll(".tab")) tab.hidden = tab.id !== name;
  if (name === "folders") loadSummaries();
  if (name === "filters") loadFilters();
  if (name === "code") loadCodeSummaries();
}

for (const button of document.querySelectorAll("#tabs button")) button.onclick = () => showTab(button.dataset.tab);

// MARK: General

function renderGeneral() {
  $("login-option").hidden = !info.canOpenAtLogin;
  $("login").checked = info.openAtLogin;
  $("tray-click-option").hidden = !info.canChooseTrayClick;
  for (const choice of document.querySelectorAll('input[name="tray-click"]')) choice.checked = choice.value === info.trayClick;
  $("center-option").hidden = !info.canCenter;
  $("center").checked = info.centered;
  $("processor").checked = info.processorOnly;
  $("keys").replaceChildren(...info.hotkey.split("+").filter(Boolean).map((key) => element("span", "key", key)));
  const note = notes[info.shortcut.method];
  $("shortcut-note").hidden = !note;
  $("shortcut-note").textContent = note || "";
  $("shortcut-command").hidden = info.shortcut.method !== "by_hand";
  $("shortcut-command").textContent = info.shortcut.command;
  $("change-shortcut").hidden = info.shortcut.method !== "grab" || recording;
  $("recording").hidden = !recording;
  renderUpdates();
}

/// Updates: the daily check, and this version or the one waiting (updates.rs).
function renderUpdates() {
  // A build without an update feed shows none of this (updatesHere, from updates.rs).
  const here = !(info.state && info.state.updatesHere === false);
  $("updates").hidden = !here;
  if (!here) return;
  $("update-checks").checked = info.updateChecks;
  $("update-info").textContent = "Once a day RayDex asks GitHub for its newest version; nothing about your files is sent. "
    + (info.installsUpdates ? "Updates install with one click."
      : "A new version is downloaded from its release page and installed as this one was.");
  const update = info.state && info.state.update;
  const version = $("update-version");
  version.classList.toggle("available", Boolean(update));
  version.textContent = !update ? `RayDex ${info.version}`
    : update.state === "downloading" ? `Downloading RayDex ${update.version}…` + (update.percent != null ? ` ${update.percent}%` : "")
    : update.state === "installing" ? `Installing RayDex ${update.version}…` : `RayDex ${update.version} is available`;
}

$("licenses").onclick = () => invoke("open_licenses").catch(fail);

$("update-version").onclick = () => {
  if (info.state && info.state.update) invoke("offer_update").catch(fail);
};
$("check-now").onclick = async () => {
  $("problem").hidden = true;
  $("check-now").disabled = true;
  try {
    await invoke("check_for_updates");
  } catch (error) {
    fail(error);
  }
  $("check-now").disabled = false;
};

/// A switch: the shell does it, or the box goes back and says why.
function wire(box, command) {
  box.addEventListener("change", async () => {
    $("problem").hidden = true;
    try {
      await invoke(command, { on: box.checked });
    } catch (error) {
      box.checked = !box.checked;
      fail(error);
    }
  });
}

wire($("login"), "set_open_at_login");
wire($("center"), "set_center_panel");
wire($("processor"), "set_processor_only");
wire($("update-checks"), "set_update_checks");
for (const choice of document.querySelectorAll('input[name="tray-click"]')) {
  choice.addEventListener("change", () => {
    $("problem").hidden = true;
    invoke("set_tray_click", { click: choice.value }).then(() => { info.trayClick = choice.value; }).catch(fail);
  });
}

// MARK: The shortcut (where RayDex grabs it itself: Windows, X11; shortcut.js)

let recording = false;

$("change-shortcut").onclick = () => {
  recording = true;
  $("problem").hidden = true;
  renderGeneral();
  recordShortcut((text) => { $("recording").textContent = text; }, (shown, problem) => {
    recording = false;
    if (shown) info.hotkey = shown;
    if (problem) fail(problem);
    renderGeneral();
  });
};

// MARK: Folders

/// How indexing goes: the status line, a bar while something's under way, the counts, and Pause or Resume.
function renderStatus() {
  const state = info.state || {};
  $("status-line").textContent = state.line || "";
  $("status-bar").hidden = state.progress == null;
  $("status-fill").style.width = `${Math.round(100 * (state.progress || 0))}%`;
  const parts = [`${(state.searchable || 0).toLocaleString()} of ${(state.files || 0).toLocaleString()} files searchable`];
  if (state.pending) parts.push(`${state.pending.toLocaleString()} waiting`);
  if (state.unfinished) parts.push(`${state.unfinished.toLocaleString()} long ${state.unfinished === 1 ? "file" : "files"} to finish`);
  $("status-detail").textContent = parts.join(" · ");
  $("pause").hidden = !info.folders?.length;
  $("pause").textContent = state.paused ? "Resume" : "Pause";
}

$("pause").onclick = () => invoke("pause_indexing", { paused: !(info.state || {}).paused }).catch(fail);

/// Whether each chosen folder can be read now. Asked of folders chosen or added only, never of a suggestion.
async function loadAccess(folders) {
  if (!folders?.length) return;
  try {
    for (const report of await invoke("folders_access", { folders })) access.set(report.folder, report);
  } catch {
    // Without it the engines' own word on a folder is used (accessOf).
  }
}

async function loadSummaries() {
  try {
    summaries = (await ask({ op: "summaries" })).roots || [];
  } catch {
    summaries = summaries || [];
  }
  await loadAccess(info.folders);
  renderFolders();
}

function renderFolders() {
  const rows = $("folder-rows");
  rows.replaceChildren();
  if (!info.folders?.length) {
    rows.append(element("div", "empty", "Nothing is searched yet. Choose Add Folders… to pick the folders RayDex should search."));
  }
  for (const folder of info.folders || []) {
    const summary = (summaries || []).find((item) => samePath(item.path, folder)) || null;
    rows.append(folderRow(folder, summary));
    if (removing && samePath(removing, folder)) rows.append(confirmRemoval(folder, summary));
  }
  const skipped = $("skipped-rows");
  skipped.replaceChildren();
  if (!info.skipped?.length) {
    skipped.append(element("div", "empty", "None. Code projects, app bundles and caches are skipped anyway."));
  }
  for (const folder of info.skipped || []) {
    const row = element("div", "row");
    const text = element("div", "text");
    text.append(element("div", "path", shown(folder)));
    row.append(text, removeButton("Search this folder again", () => {
      setSkipped(info.skipped.filter((path) => path !== folder));
    }));
    skipped.append(row);
  }
}

/// The fields: set from the settings when the window opens or they change, never while you're editing them.
function renderFields() {
  $("types").value = (info.skipTypes || []).join(", ");
  const hours = info.indexHours || { on: false, start: 60, end: 420 };
  $("hours").checked = hours.on;
  $("times").hidden = !hours.on;
  $("hours-start").value = clock(hours.start);
  $("hours-end").value = clock(hours.end);
}

/// The "Describe documents" switch and its note: as saved, and the model's download named until it is here. Switched on, it
/// also switches on what the model needs, and the note says so while that is still off.
function renderDescribe() {
  $("describe-documents").checked = Boolean(info.describeDocuments);
  $("describe-info").textContent = describeNote(info.code?.purposeModel);
  const items = info.models?.items || [];
  const purpose = items.find((item) => item.id === "purpose");
  const also = purpose && !$("describe-documents").checked ? alsoTurnsOn(purpose, items) : "";
  if (also) $("describe-info").textContent += ` ${also}`;
  // On, with its model switched off in Models: it waits, and keeps what it wrote.
  if (purpose && !purpose.on && $("describe-documents").checked) {
    $("describe-info").textContent = `Waiting: “${purpose.title}” is switched off in Models. What was written is kept.`;
  }
}

/// The "Read PDFs with the new engine" switch: on when the saved PDF engine is "rust", which a settings file without the key means.
function renderPdf() {
  $("pdf-rust").checked = info.pdfEngine === "rust";
}

/// A folder searched (with `code`, a code folder): its name, where it is, what's in it, how much of it is indexed, and
/// Remove.
function folderRow(folder, summary, code = false) {
  const row = element("div", "row");
  const text = element("div", "text");
  const standing = accessOf(summary, access.get(folder));
  const refused = standing === "refused";
  const name = element("div", "name", nameOf(folder));
  if (standing === "missing") name.append(element("span", "flag", "Not connected"));
  else if (refused) name.append(element("span", "flag", "No access"));
  text.append(name, element("div", "path", shown(folder)));
  if (refused) text.append(element("div", "problem-line", REFUSED_TEXT));
  else if (summary && Object.keys(summary.kinds || {}).length) text.append(element("div", "counts", countsText(summary.kinds)));
  if (code && !refused) text.append(structureOption(folder), purposeOption(folder));
  const side = element("div", "side");
  if (refused && access.get(folder)?.pane) {
    // The system's own list of who may read what: the person allows it there.
    const allow = element("button", "allow", "Open Privacy Settings");
    allow.title = "Allow RayDex to read this folder in System Settings";
    allow.onclick = () => invoke("open_privacy_settings", { folder }).catch(fail);
    side.append(allow);
  }
  if (summary && refused) {
    if (summary.files) side.append(element("div", "states", `${summary.files.toLocaleString()} ${summary.files === 1 ? "file" : "files"} kept in the index`));
  } else if (summary) {
    side.append(element("div", "indexed", standing === "missing" ? "Kept for when it's back"
      : `${summary.indexed.toLocaleString()} of ${summary.files.toLocaleString()} indexed`));
    // What the last sync never queued from this folder, by reason (the helper's left_out, through the status). These are
    // files the filters left out (their type, their place), not files that failed: those are "couldn't be read".
    const leftOutKey = Object.keys((info.state || {}).leftOut || {}).find((path) => samePath(path, folder));
    const leftOut = code || !leftOutKey ? {} : info.state.leftOut[leftOutKey];
    const states = [
      summary.pending ? `${summary.pending.toLocaleString()} waiting` : null,
      summary.unfinished ? `${summary.unfinished.toLocaleString()} long ${summary.unfinished === 1 ? "file" : "files"} to finish` : null,
      summary.skipped ? `${summary.skipped.toLocaleString()} skipped` : null,
      summary.failed ? `${summary.failed.toLocaleString()} couldn't be read` : null,
      leftOutLabel(leftOut),
    ].filter(Boolean).join(" · ");
    if (states) {
      const line = element("div", "states", states);
      const reasons = reasonLines(leftOut, summary.skipped_reasons || {});
      if (reasons.length) {
        const why = element("button", "why", "why");
        why.title = "Why some files aren't searchable";
        const list = element("div", "reasons");
        list.hidden = true;
        for (const reason of reasons) list.append(element("div", null, reason));
        why.onclick = () => { list.hidden = !list.hidden; };
        line.append(" ", why);
        text.append(list);
      }
      side.append(line);
    }
  }
  row.append(text, side, removeButton(code ? "Stop searching the code in this folder" : "Stop searching this folder", () => {
    if (code) {
      removingCode = folder;
      renderCode();
    } else {
      removing = folder;
      renderFolders();
    }
  }));
  return row;
}

/// One code folder's switch for reading its classes and methods. Off until chosen; the engine does it in the background
/// once the folder's files are indexed.
function structureOption(folder) {
  const label = element("label", "structure");
  const box = element("input");
  box.type = "checkbox";
  box.checked = (info.code?.structure || []).includes(folder);
  box.addEventListener("change", async () => {
    $("problem").hidden = true;
    try {
      await invoke("set_structure", { folder, on: box.checked });
      const others = (info.code.structure || []).filter((path) => path !== folder);
      info.code.structure = box.checked ? [...others, folder] : others;
      if (!box.checked) info.code.purpose = (info.code.purpose || []).filter((path) => path !== folder);
      renderCode();
    } catch (error) {
      box.checked = !box.checked;
      fail(error);
    }
  });
  label.append(box, "Understand classes and methods");
  return label;
}

/// What describing every method costs, from the number of methods (the engine counts them in the outlines) at the measured
/// 0.84 seconds a method, twice that at the default pace of working in the background.
const SECONDS_PER_METHOD = 0.84;
const BACKGROUND_SLOWDOWN = 2;

function hoursText(methods) {
  const hours = (methods * SECONDS_PER_METHOD * BACKGROUND_SLOWDOWN) / 3600;
  if (hours < 1) return "less than an hour";
  const rounded = Math.round(hours);
  return `about ${rounded.toLocaleString()} ${rounded === 1 ? "hour" : "hours"}`;
}

/// The line under the switch, before it is on: the download, and the time. The count comes from the engine when asked.
function costLine(methods, outlined, capped = false) {
  const parts = [];
  if ((info.code?.purposeModel || {}).state !== "ready") parts.push("Downloads a 1.3 GB model once.");
  if (methods === 0) {
    parts.push(outlined ? "No methods to describe yet." : "Counts the methods once they are read.");
  } else {
    parts.push(`${methods.toLocaleString()}${capped ? " or more" : ""} ${methods === 1 ? "method" : "methods"}${outlined && !capped ? "" : " so far"}, ${hoursText(methods)}${capped ? " or more" : ""} in the background.`);
  }
  return parts.join(" ");
}

/// What the model's download is doing, as a line under the switch while it is on, and whether it can be tried again.
function modelLine() {
  const model = info.code?.purposeModel || {};
  // Switched off in Models while this is on: nothing downloads, and what was written is kept. The same command switches it on.
  const item = (info.models?.items || []).find((one) => one.id === "purpose");
  if (item && !item.on) return { text: `Waiting: “${item.title}” is switched off in Models.`, retry: true, label: "Switch on" };
  if (model.state === "downloading") {
    const percent = model.total ? Math.min(99, Math.floor((100 * (model.bytes || 0)) / model.total)) : 0;
    return { text: `Downloading the model… ${percent}%`, retry: false };
  }
  if (model.state === "checking") return { text: "Checking the model…", retry: false };
  if (model.state === "failed") return { text: `The model couldn't be downloaded: ${model.why || "try again"}`, retry: true };
  if (model.state === "none") return { text: "The model isn't downloaded yet.", retry: true };
  return { text: "", retry: false };
}

/// One code folder's switch for describing what each method does. Needs the first switch; the engine does it in the
/// background after the structure is read.
function purposeOption(folder) {
  const wrap = element("div", "purpose");
  const label = element("label", "structure");
  const box = element("input");
  box.type = "checkbox";
  const structure = (info.code?.structure || []).includes(folder);
  box.checked = structure && (info.code?.purpose || []).includes(folder);
  box.disabled = !structure;
  label.append(box, "Describe what each method does");
  const note = element("div", "purpose-note");
  const show = () => {
    note.textContent = "";
    const line = box.checked ? modelLine() : { text: "", retry: false };
    note.textContent = line.text;
    if (line.retry) {
      const again = element("button", "retry", line.label || "Try again");
      again.onclick = () => invoke("retry_purpose_model").catch(fail);
      note.append(" ", again);
    }
    note.hidden = !note.textContent;
  };
  show();
  wrap.append(label, note);
  if (structure && !box.checked) {
    // The cost, asked once the row is up: a folder that was never counted says what it can.
    note.hidden = false;
    note.textContent = "Counting the methods…";
    invoke("ask", { request: { op: "purpose_count", folder } }).then((count) => {
      if (!box.checked) note.textContent = costLine(count.methods || 0, count.not_outlined === 0 && count.structure, count.capped === true);
    }).catch(() => { note.hidden = true; });
  }
  box.addEventListener("change", async () => {
    $("problem").hidden = true;
    try {
      await invoke("set_purpose", { folder, on: box.checked });
      const others = (info.code.purpose || []).filter((path) => path !== folder);
      info.code.purpose = box.checked ? [...others, folder] : others;
      if (box.checked) await refresh(); else show();
    } catch (error) {
      box.checked = !box.checked;
      fail(error);
    }
  });
  return wrap;
}

/// "Stop searching “Pictures”?", in place, as the Mac app asks.
function confirmRemoval(folder, summary, code = false) {
  const box = element("div", "confirm");
  const files = summary ? `Its ${summary.files.toLocaleString()} ${summary.files === 1 ? "file leaves" : "files leave"}` : "Its files leave";
  const last = code && (info.code?.folders || []).length === 1;
  box.append(element("p", "", code
    ? `Stop searching the code in “${nameOf(folder)}”? ${files} the code index.${last ? " That turns code search off." : ""}`
    : `Stop searching “${nameOf(folder)}”? ${files} the index. Adding it back later indexes them again.`));
  const actions = element("div", "actions");
  const cancel = element("button", "", "Cancel");
  cancel.onclick = () => {
    removing = removingCode = null;
    renderFolders();
    renderCode();
  };
  const remove = element("button", "danger", "Remove");
  remove.onclick = async () => {
    removing = removingCode = null;
    try {
      await invoke(code ? "remove_code_folder" : "remove_folder", { folder });
    } catch (error) {
      fail(error);
    }
    await refresh();
  };
  actions.append(cancel, remove);
  box.append(actions);
  return box;
}

function removeButton(title, action) {
  const button = element("button", "remove", "−");
  button.title = title;
  button.setAttribute("aria-label", title);
  button.onclick = action;
  return button;
}

async function setSkipped(skipped) {
  try {
    await invoke("set_skipped", { skipped });
  } catch (error) {
    fail(error);
  }
  await refresh();
}

$("add-folders").onclick = () => invoke("choose_folders").catch(fail);
$("skip-folder").onclick = async () => {
  const picked = await invoke("pick_folders");
  if (picked.length) setSkipped([...(info.skipped || []), ...picked.filter((path) => !info.skipped.includes(path))]);
};

// File types: applied on Return, and when the field is left.
async function applyTypes() {
  try {
    info.skipTypes = await invoke("set_skip_types", { types: $("types").value });
    $("types").value = info.skipTypes.join(", ");
  } catch (error) {
    fail(error);
  }
}
$("types").addEventListener("keydown", (event) => { if (event.key === "Enter") applyTypes(); });
$("types").addEventListener("blur", applyTypes);

async function applyHours() {
  const on = $("hours").checked;
  const hours = { on, start: minutes($("hours-start").value, 60), end: minutes($("hours-end").value, 420) };
  $("times").hidden = !on;
  try {
    await invoke("set_index_hours", hours);
    info.indexHours = hours;
  } catch (error) {
    fail(error);
  }
}
$("hours").addEventListener("change", applyHours);
$("hours-start").addEventListener("change", applyHours);
$("hours-end").addEventListener("change", applyHours);

$("describe-documents").addEventListener("change", async () => {
  $("problem").hidden = true;
  try {
    await invoke("set_describe_documents", { on: $("describe-documents").checked });
    info.describeDocuments = $("describe-documents").checked;
    renderDescribe();
  } catch (error) {
    $("describe-documents").checked = !$("describe-documents").checked;
    fail(error);
  }
});

$("pdf-rust").addEventListener("change", async () => {
  $("problem").hidden = true;
  const engine = $("pdf-rust").checked ? "rust" : "swift";
  try {
    await invoke("set_pdf_engine", { engine });
    info.pdfEngine = engine;
    renderPdf();
  } catch (error) {
    $("pdf-rust").checked = !$("pdf-rust").checked;
    fail(error);
  }
});

// MARK: Code

async function loadCodeSummaries() {
  if (!(info.code?.folders || []).length) {
    codeSummaries = [];
  } else {
    try {
      codeSummaries = (await ask({ op: "summaries", code: true })).roots || [];
    } catch {
      codeSummaries = codeSummaries || [];
    }
    await loadAccess(info.code.folders);
  }
  renderCode();
}

function renderCode() {
  const code = info.code || { folders: [], editors: [], editor: "default" };
  const on = code.folders.length > 0;
  // How far the code index is, over all code folders.
  const total = { files: 0, indexed: 0, pending: 0 };
  for (const summary of codeSummaries || []) {
    for (const name of Object.keys(total)) total[name] += summary[name] || 0;
  }
  $("code-status").hidden = !on || codeSummaries == null;
  $("code-status-line").textContent = total.pending
    ? `Reading code: ${total.indexed.toLocaleString()} of ${total.files.toLocaleString()} files`
    : `${total.indexed.toLocaleString()} ${total.indexed === 1 ? "file" : "files"} of code searchable`;
  const size = info.storage?.codeBytes;
  $("code-status-detail").textContent = size ? `The code index takes ${bytes(size)}` : "";

  const rows = $("code-rows");
  rows.replaceChildren();
  if (!on) rows.append(element("div", "empty", "Code search is off. Choose the folders that hold your code to turn it on."));
  for (const folder of code.folders) {
    const summary = (codeSummaries || []).find((item) => samePath(item.path, folder)) || null;
    rows.append(folderRow(folder, summary, true));
    if (removingCode && samePath(removingCode, folder)) rows.append(confirmRemoval(folder, summary, true));
  }
  $("add-code").textContent = on ? "Add Folders…" : "Choose Code Folders…";

  const select = $("code-editor");
  const options = [...code.editors, { id: "default", name: "The file's default app" }];
  select.replaceChildren(...options.map((editor) => {
    const option = element("option", "", editor.name);
    option.value = editor.id;
    return option;
  }));
  select.value = code.editor;
  $("code-off").hidden = !on || !$("code-off-confirm").hidden;
}

$("add-code").onclick = () => invoke("choose_code_folders").catch(fail);
$("code-editor").addEventListener("change", async () => {
  try {
    await invoke("set_code_editor", { editor: $("code-editor").value });
    info.code.editor = $("code-editor").value;
  } catch (error) {
    fail(error);
  }
});
$("code-off").onclick = () => {
  const size = info.storage?.codeBytes;
  $("code-off-text").textContent = "Turn off code search? Its index" + (size ? ` (${bytes(size)})` : "")
    + " is deleted, and turning it on again reads the code again.";
  $("code-off-confirm").hidden = false;
  $("code-off").hidden = true;
};
$("code-off-cancel").onclick = () => {
  $("code-off-confirm").hidden = true;
  renderCode();
};
$("code-off-go").onclick = async () => {
  $("code-off-confirm").hidden = true;
  try {
    await invoke("turn_off_code");
  } catch (error) {
    fail(error);
  }
  await refresh();
};

// MARK: Open files with

/// The apps chosen for file types (Open With… on a result, "Always use this app"): each with Remove, and a note when the
/// app is gone (that type then opens in the system's default).
function renderOpenWith(list = info.openWith || []) {
  info.openWith = list;
  const rows = $("open-with-rows");
  rows.replaceChildren();
  if (!list.length) rows.append(element("div", "empty", "No file type has an app chosen."));
  for (const choice of list) {
    const row = element("div", "row");
    const text = element("div", "text");
    const name = element("div", "name", `.${choice.extension} files open in ${choice.name}`);
    if (!choice.available) name.append(element("span", "flag", "no longer installed"));
    text.append(name);
    if (!choice.available) text.append(element("div", "path", "They open in the system's default app until you choose another."));
    row.append(text, removeButton(`Open .${choice.extension} files in the system's default app again`, async () => {
      try {
        renderOpenWith(await invoke("clear_open_with", { extension: choice.extension }));
      } catch (error) {
        fail(error);
      }
    }));
    rows.append(row);
  }
}

// MARK: Models

/// The list of downloads: each with its switch, what it adds, its size and state. Switching on downloads it; switching off
/// stops using it and keeps the file, with a button to delete it and give the space back.
function renderModels() {
  const models = info.models || { items: [], left: [] };
  $("models-summary").textContent = modelsSummary(models);
  $("model-rows").replaceChildren(...models.items.map(modelRow));
  const left = leftOutNote(models.left);
  $("models-left").hidden = !left;
  $("models-left").textContent = left;
  pathButton($("models-path"), models.folder);
  $("models-shared").hidden = models.borrowed !== true;
}

function modelRow(item) {
  const row = element("div", "row model-row");
  const box = element("input");
  box.type = "checkbox";
  box.checked = item.on;
  box.id = `model-${item.id}`;
  box.disabled = info.models.borrowed === true && !item.present;
  const text = element("div", "text");
  const name = element("label", "name", item.title);
  name.htmlFor = box.id;
  name.append(element("span", "flag", item.size));
  text.append(name, element("div", "path", item.enables));
  const status = modelStatus(item);
  const line = element("div", `model-status${status.tone ? ` ${status.tone}` : ""}`, status.text);
  text.append(line);
  // What comes with it, said where the person decides: on brings what it needs; off takes with it what needs it.
  const together = item.on ? alsoTurnsOff(item, info.models.items) : [alsoTurnsOn(item, info.models.items)].filter(Boolean);
  if (item.on && together.length) text.append(element("div", "path", `Switching it off also switches off ${together.map((title) => `“${title}”`).join(" and ")}.`));
  else if (!item.on && together.length) text.append(element("div", "path", together[0]));
  const actions = element("div", "model-actions");
  if (status.retry) {
    const again = element("button", "retry", "Try again");
    again.onclick = () => invoke("retry_model", { id: item.id }).catch(fail);
    actions.append(again);
  }
  if (item.canDelete && deleting !== item.id) {
    const remove = element("button", "", "Delete…");
    remove.title = `Delete the file and free ${item.size}`;
    remove.onclick = () => { deleting = item.id; renderModels(); };
    actions.append(remove);
  }
  if (deleting === item.id) {
    const sure = element("div", "confirm");
    sure.append(element("p", "", deleteQuestion(item)));
    const buttons = element("div", "actions");
    const cancel = element("button", "", "Cancel");
    cancel.onclick = () => { deleting = null; renderModels(); };
    const go = element("button", "danger", "Delete");
    go.onclick = async () => {
      try {
        info.models = await invoke("delete_model", { id: item.id });
      } catch (error) {
        fail(error);
      }
      deleting = null;
      renderModels();
    };
    buttons.append(cancel, go);
    sure.append(buttons);
    text.append(sure);
  }
  box.addEventListener("change", async () => {
    $("problem").hidden = true;
    try {
      info.models = await invoke("set_model", { id: item.id, on: box.checked });
      renderModels();
      renderDescribe();
    } catch (error) {
      box.checked = !box.checked;
      fail(error);
    }
  });
  row.append(box, text, actions);
  return row;
}

// MARK: Storage

function renderStorage() {
  const storage = info.storage || {}, model = (info.state || {}).model || {};
  const states = { ready: "Downloaded", off: "Switched off", queued: "Waiting for another download", checking: "Checking…", waiting: "Waiting for the network", failed: "The download stopped" };
  $("model-status").textContent = model.state === "downloading"
    ? `Downloading · ${model.total ? Math.floor((100 * model.bytes) / model.total) : 0}%` : states[model.state] || "";
  pathButton($("model-path"), storage.models);
  $("model-shared").hidden = storage.modelsBorrowed !== true;
  $("index-size").textContent = bytes(storage.indexBytes || 0) + (storage.codeBytes ? ` (code ${bytes(storage.codeBytes)})` : "");
  pathButton($("index-path"), storage.index);
  $("version").textContent = `RayDex ${info.version || ""} · EmbeddingGemma 2 by Google (Apache 2.0), run by llama.cpp (MIT).`;
  $("licenses").hidden = !info.licenses;
}

/// A folder's path; a click shows it in the file manager.
function pathButton(button, path) {
  button.replaceChildren();
  if (!path) return;
  const inner = document.createElement("bdi");
  inner.textContent = shown(path);
  button.append(inner);
  button.title = isWindows ? "Show in Explorer" : "Show in Files";
  button.onclick = () => invoke("reveal", { path }).catch(fail);
}

// MARK: Words

function countsText(kinds) {
  const part = (count, one, many) => (count > 0 ? `${count.toLocaleString()} ${count === 1 ? one : many}` : null);
  return [
    part((kinds.image || 0) + (kinds.screenshot || 0), "picture", "pictures"),
    part(kinds.pdf, "PDF", "PDFs"),
    part(kinds.doc, "document", "documents"),
    part(kinds.audio, "recording", "recordings"),
    part(kinds.video, "video", "videos"),
    part(kinds.code, "file of code", "files of code"),
  ].filter(Boolean).join(" · ");
}

/// Sizes the way file managers count them: "62 KB", "2.1 MB".
function bytes(count) {
  if (count < 1000) return `${count} bytes`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = count / 1000, unit = 0;
  while (value >= 1000 && unit < units.length - 1) { value /= 1000; unit += 1; }
  return `${value >= 10 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

function clock(minute) {
  return `${String(Math.trunc(minute / 60) % 24).padStart(2, "0")}:${String(minute % 60).padStart(2, "0")}`;
}

function minutes(text, fallback) {
  const match = /^(\d{1,2}):(\d{2})/.exec(text || "");
  return match ? Number(match[1]) * 60 + Number(match[2]) : fallback;
}

function nameOf(path) {
  return path.split(/[\\/]/).filter(Boolean).pop() || path;
}

function shown(path) {
  return isWindows ? path.replaceAll("/", "\\") : path;
}

function samePath(a, b) {
  const plain = (path) => (path || "").replaceAll("\\", "/").replace(/\/$/, "");
  return isWindows ? plain(a).toLowerCase() === plain(b).toLowerCase() : plain(a) === plain(b);
}

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

function fail(error) {
  $("problem").textContent = String(error);
  $("problem").hidden = false;
}

// MARK: Filters
// The Filters tab: the ignore list (checked as one types), what code folders leave out, which code file types they keep,
// and a preview of what that leaves. The logic is in filters-core.js. A failed call shows its message in the problem line
// and leaves the tab's controls off.

// The shell's commands for Filters and Computer use, in one place. A name or a shape that differs from what the shell
// answers is fixed here and nowhere else.
const commands = {
  filtersGet: () => invoke("filters_get"),
  filtersCheck: (ignore) => invoke("filters_check", { ignore }),
  filtersCount: (draft) => invoke("filters_count", { draft }),
  filtersSave: (draft) => invoke("filters_save", { draft }),
  limitsGet: () => invoke("limits_get"),
  limitsSave: (draft) => invoke("limits_save", { draft }),
};

let filters = null;               // { saved, draft, presetList } once filters_get has answered
let problemTimer = null;          // the ignore list is checked 400 ms after the last key
const checkLatest = sequencer();  // only the newest check's answer is shown
const countLatest = sequencer();  // only the newest count's answer is shown
let counting = false;             // a count is under way
let counted = null;               // the last count, added up over its folders (countTotals)

/// The presets' checkboxes, in the shell's order: a title, a line, and the first patterns in the code font.
function renderPresets(list) {
  const box = $("presets");
  box.replaceChildren();
  for (const preset of list) {
    const id = `preset-${preset.key}`;
    const input = element("input");
    input.type = "checkbox";
    input.id = id;
    input.addEventListener("change", () => edit((draft) => { draft.presets[preset.key] = input.checked; }));
    const name = element("label", "name", preset.title);
    name.htmlFor = id;
    const text = element("span", "text");
    text.append(name, element("span", "info", preset.line));
    if (preset.patterns.length) text.append(element("code", "patterns", preset.patterns.slice(0, 3).join(", ")));
    const row = element("div", "option");
    row.append(input, text);
    box.append(row);
  }
}

/// A change to the draft: made on a copy, then the page follows it. Nothing happens before the file is read.
function edit(change) {
  if (!filters) return;
  const next = structuredClone(filters.draft);
  change(next);
  filters.draft = next;
  afterEdit();
}

function afterEdit() {
  $("filters-saved").hidden = true;
  countLatest.cancel();
  if (counting || counted) {
    counting = false;
    counted = null;
    $("preview-line").textContent = "The draft has changed. Preview again to count it.";
    $("preview-note").hidden = true;
    $("unavailable").hidden = true;
    $("reasons").hidden = true;
  }
  updateFilterButtons();
  renderTypeMode();
  renderChips();
}

/// Save and Revert are on when something changed; Save also needs at least one type (or All types).
function updateFilterButtons() {
  const changed = Boolean(filters) && filtersChanged(filters.draft, filters.saved);
  const ready = !filters || typesReady(filters.draft.codeTypes);
  $("filters-save").disabled = !changed || !ready;
  $("filters-revert").disabled = !changed;
  $("types-empty").hidden = ready;
}

/// The controls are off until the file is read, and when it can't be.
function setFilterControls(on) {
  for (const control of document.querySelectorAll("#filters textarea, #filters input, #filters button.example, #preview-run")) {
    control.disabled = !on;
  }
}

function renderFilters() {
  const draft = filters ? filters.draft : null;
  $("ignore").value = draft ? draft.ignore : "";
  for (const preset of filters ? filters.presetList : []) {
    $(`preset-${preset.key}`).checked = Boolean(draft.presets[preset.key]);
  }
  for (const radio of document.querySelectorAll('input[name="types-mode"]')) {
    radio.checked = Boolean(draft) && (radio.value === "all") === (draft.codeTypes === "all");
  }
  $("type-add").value = "";
  counting = false;
  counted = null;
  countLatest.cancel();
  $("preview-line").textContent = "";
  $("preview-note").hidden = true;
  $("unavailable").hidden = true;
  $("reasons").hidden = true;
  setFilterControls(Boolean(draft));
  renderTypeMode();
  renderChips();
  updateFilterButtons();
}

function renderTypeMode() {
  $("type-panel").hidden = !filters || filters.draft.codeTypes === "all";
}

/// One chip per usual type, then the others the person added. On: the type is read. Once a count is there, its number.
function renderChips() {
  const on = filters && filters.draft.codeTypes !== "all" ? filters.draft.codeTypes.only : [];
  const extra = on.filter((type) => !USUAL_TYPES.includes(type));
  $("chips").replaceChildren(...[...USUAL_TYPES, ...extra].map((type) => {
    const pressed = on.includes(type);
    const chip = element("button", "chip");
    chip.type = "button";
    chip.disabled = !filters;
    chip.setAttribute("aria-pressed", String(pressed));
    chip.append(element("span", "tick", pressed ? "✓" : ""), element("span", null, `.${type}`));
    if (counted && counted.byType[type] != null) chip.append(element("span", "chip-count", counted.byType[type].toLocaleString("en-US")));
    chip.onclick = () => edit((draft) => { draft.codeTypes = toggleType(draft.codeTypes, type, !pressed); });
    return chip;
  }));
}

function addTypeField() {
  const text = $("type-add").value;
  if (!filters || !text.trim()) return;
  const added = addTypes(filters.draft.codeTypes, text);
  if (added !== "all" && added.only.length > TYPES_LIMIT) {
    fail(`A folder list can name at most ${TYPES_LIMIT} file types.`);
    return;
  }
  $("type-add").value = "";
  edit((draft) => { draft.codeTypes = added; });
}

async function loadFilters() {
  if (filters) return;
  try {
    const answer = await commands.filtersGet();
    const saved = readFilters(answer);
    filters = { saved, draft: structuredClone(saved), presetList: readPresetList(answer) };
    renderPresets(filters.presetList);
    renderFilters();
    checkIgnore();
  } catch (error) {
    fail(error);
    renderFilters();
  }
}

function onIgnoreInput() {
  edit((draft) => { draft.ignore = $("ignore").value; });
  checkLatest.cancel();
  clearTimeout(problemTimer);
  problemTimer = setTimeout(checkIgnore, 400);
}

async function checkIgnore() {
  problemTimer = null;
  if (!filters) return;
  const id = checkLatest.next();
  try {
    const answer = await commands.filtersCheck(filters.draft.ignore);
    if (!checkLatest.isCurrent(id)) return;
    const result = problemLines(answer);
    const rows = result.lines.map((line) => element("div", null, line.text));
    if (result.more) rows.push(element("div", null, `${result.more.toLocaleString("en-US")} more lines have problems.`));
    $("ignore-problems").replaceChildren(...rows);
  } catch (error) {
    if (checkLatest.isCurrent(id)) fail(error);
  }
}

$("ignore").addEventListener("input", onIgnoreInput);
for (const example of document.querySelectorAll(".example")) {
  example.onclick = () => {
    if (!filters) return;
    const box = $("ignore");
    box.value = box.value === "" || box.value.endsWith("\n") ? box.value + example.dataset.line : `${box.value}\n${example.dataset.line}`;
    onIgnoreInput();
  };
}
for (const radio of document.querySelectorAll('input[name="types-mode"]')) {
  radio.addEventListener("change", () => edit((draft) => { draft.codeTypes = switchTypes(draft.codeTypes, radio.value); }));
}
$("type-add").addEventListener("keydown", (event) => { if (event.key === "Enter") addTypeField(); });
$("type-add").addEventListener("blur", addTypeField);

/// Counts what the draft would leave in, over the folders. The newest request wins; the shell ends an older one.
async function runCount() {
  if (!filters) return;
  const id = countLatest.next();
  counting = true;
  counted = null;
  $("preview-line").textContent = "Counting the files… Changing anything here cancels this.";
  $("preview-note").hidden = true;
  $("unavailable").hidden = true;
  $("reasons").hidden = true;
  renderChips();
  try {
    const answer = await commands.filtersCount(readFilters(filters.draft));
    if (!countLatest.isCurrent(id)) return;
    counting = false;
    const totals = countTotals(answer);
    counted = totals;
    if (totals.noRoots) {
      $("preview-line").textContent = "Choose folders first.";
    } else {
      $("preview-line").textContent = countSummary(totals.kept, totals.leftOut, totals.atLeast);
      $("preview-note").textContent = "The count stopped after 30 seconds.";
      $("preview-note").hidden = !totals.atLeast;
      $("unavailable-summary").textContent = unavailableText(totals.unavailable.length);
      $("unavailable-list").replaceChildren(...totals.unavailable.map((path) => element("div", "path", shown(path))));
      $("unavailable").hidden = totals.unavailable.length === 0;
      $("reasons-body").replaceChildren(...totals.rows.map((row) => {
        const tr = element("tr");
        tr.append(element("td", null, row.reason), element("td", "num", row.count.toLocaleString("en-US")));
        return tr;
      }));
      $("reasons").hidden = totals.rows.length === 0;
    }
    renderChips();
  } catch (error) {
    if (!countLatest.isCurrent(id)) return;
    counting = false;
    $("preview-line").textContent = "";
    fail(error);
  }
}
$("preview-run").onclick = runCount;

$("filters-save").onclick = async () => {
  if (!filters || !filtersChanged(filters.draft, filters.saved) || !typesReady(filters.draft.codeTypes)) return;
  const sent = readFilters(filters.draft);
  try {
    await commands.filtersSave(sent);
    filters.saved = sent;
    $("filters-saved").hidden = false;
  } catch (error) {
    fail(error);
  }
  updateFilterButtons();
};

$("filters-revert").onclick = () => {
  if (!filters) return;
  filters.draft = structuredClone(filters.saved);
  $("filters-saved").hidden = true;
  renderFilters();
  checkIgnore();
};

// MARK: Computer use
// The limits: speed, memory, threads and the three switches. Each change is saved 400 ms after the last one. The shell's
// ranges set the controls' ranges; the values it really used and its texts about what it changed are shown when they came
// back. The hours stay in Folders, as they were (limits_save ignores them).

let limitsState = null;           // { saved, draft, ranges } once limits_get has answered
let limitsTimer = null;
const limitsLatest = sequencer();

function megabytes(value) {
  return `${value.toLocaleString("en-US")} MB`;
}

/// The shell's texts about what it changed to fit, each on its line; none when nothing changed.
function showChanges(texts) {
  const box = $("limits-fit");
  box.replaceChildren(...texts.map((text) => element("div", null, text)));
  box.hidden = texts.length === 0;
}

async function loadLimits() {
  try {
    const answer = await commands.limitsGet();
    const saved = limitsOf(answer);
    limitsState = { saved, draft: { ...saved }, ranges: limitRanges(answer) };
  } catch (error) {
    limitsState = null;
    fail(error);
  }
  renderLimits();
}

function renderLimits() {
  const draft = limitsState ? limitsState.draft : null;
  const ranges = limitsState ? limitsState.ranges : limitRanges({});
  for (const radio of document.querySelectorAll('input[name="share"]')) radio.checked = Boolean(draft) && radio.value === draft.share;
  const slider = $("memory");
  slider.min = "0";
  slider.max = String(memoryStops(ranges.memoryMb));
  slider.step = "1";
  slider.value = String(draft ? memoryIndex(draft.memoryMb, ranges.memoryMb) : 0);
  $("memory-value").textContent = draft ? megabytes(draft.memoryMb) : "";
  $("threads").min = String(ranges.threads[0]);
  $("threads").max = String(ranges.threads[1]);
  $("threads").value = draft ? String(draft.threads) : "";
  $("battery-below").min = String(ranges.minBatteryPercent[0]);
  $("battery-below").max = String(ranges.minBatteryPercent[1]);
  $("battery-below").value = draft ? String(draft.minBatteryPercent) : "";
  $("quiet-active").checked = Boolean(draft && draft.quietWhenPersonActive);
  $("low-power").checked = Boolean(draft && draft.pauseOnLowPower);
  $("battery").checked = Boolean(draft && draft.indexOnBattery);
  $("battery-times").hidden = !(draft && draft.indexOnBattery);
  for (const control of document.querySelectorAll('#computer-use input[name="share"], #memory, #threads, #quiet-active, #low-power, #battery, #battery-below')) {
    control.disabled = !draft;
  }
}

/// A change to one limit: the draft takes it, and the save waits 400 ms.
function editLimit(key, value) {
  if (!limitsState || value == null) return;
  limitsState.draft = setLimit(limitsState.draft, key, value);
  showChanges([]);
  clearTimeout(limitsTimer);
  limitsTimer = setTimeout(saveLimits, 400);
}

async function saveLimits() {
  limitsTimer = null;
  if (!limitsState || !limitsChanged(limitsState.draft, limitsState.saved)) return;
  const sent = { ...limitsState.draft };
  const id = limitsLatest.next();
  try {
    const answer = await commands.limitsSave(sent);
    if (!limitsLatest.isCurrent(id)) return;
    limitsState.saved = { ...sent, ...limitsOf(answer) };
    limitsState.ranges = limitRanges(answer);
    if (!limitsChanged(limitsState.draft, sent)) limitsState.draft = { ...limitsState.saved };
    renderLimits();
    showChanges(limitChanges(answer));
  } catch (error) {
    if (!limitsLatest.isCurrent(id)) return;
    if (!limitsChanged(limitsState.draft, sent)) limitsState.draft = { ...limitsState.saved };
    renderLimits();
    fail(error);
  }
}

for (const radio of document.querySelectorAll('input[name="share"]')) {
  radio.addEventListener("change", () => editLimit("share", radio.value));
}
$("memory").addEventListener("input", () => {
  if (!limitsState) return;
  const value = memoryAt(Number($("memory").value), limitsState.ranges.memoryMb);
  $("memory-value").textContent = megabytes(value);
  editLimit("memoryMb", value);
});
$("threads").addEventListener("input", () => editLimit("threads", wholeNumber($("threads").value)));
$("battery-below").addEventListener("input", () => editLimit("minBatteryPercent", wholeNumber($("battery-below").value)));
$("quiet-active").addEventListener("change", () => editLimit("quietWhenPersonActive", $("quiet-active").checked));
$("low-power").addEventListener("change", () => editLimit("pauseOnLowPower", $("low-power").checked));
$("battery").addEventListener("change", () => {
  $("battery-times").hidden = !$("battery").checked;
  editLimit("indexOnBattery", $("battery").checked);
});

// MARK: Start

async function refresh() {
  info = await invoke("settings_info");
  info.models = await invoke("models_info");
  renderGeneral();
  renderStatus();
  renderFolders();
  renderFields();
  renderDescribe();
  renderPdf();
  renderStorage();
  renderCode();
  renderModels();
  renderOpenWith();
  if (!$("folders").hidden) loadSummaries();
  if (!$("code").hidden) loadCodeSummaries();
}

// Back from the code folders window (or anything else that changed the settings): shown as they are now.
window.addEventListener("focus", () => { refresh().catch(() => {}); });

// Indexing as it goes, and what's indexed under each folder at most every two seconds.
let summariesTimer = null;
// The descriptions' model while it downloads.
tauri.event.listen("purpose-model", ({ payload }) => {
  if (!info.code) return;
  invoke("models_info").then((models) => { info.models = models; renderModels(); renderDescribe(); }).catch(() => {});
  const was = (info.code.purposeModel || {}).state;
  info.code.purposeModel = payload;
  if (payload.state !== was || payload.state !== "downloading") {
    renderCode();
    renderDescribe();
  }
  else for (const note of document.querySelectorAll(".purpose-note")) {
    if (note.textContent.startsWith("Downloading")) note.textContent = modelLine().text;
  }
});

// The models: a download going on, or a switch changed from elsewhere.
tauri.event.listen("models", ({ payload }) => {
  info.models = payload;
  renderModels();
  renderDescribe();
});

tauri.event.listen("state", ({ payload }) => {
  const before = info.state || {};
  info.state = payload;
  renderStatus();
  renderStorage();
  renderUpdates();
  // The code index's progress isn't in the state: its folders are asked again while the tab is up.
  const counts = payload.searchable !== before.searchable || payload.pending !== before.pending;
  const load = !$("folders").hidden && counts ? loadSummaries : !$("code").hidden ? loadCodeSummaries : null;
  if (load && !summariesTimer) {
    summariesTimer = setTimeout(() => { summariesTimer = null; load(); }, 2000);
  }
});

async function start() {
  // The Filters and Computer use controls are built and kept off until their answers come (each loads on its own, so a
  // missing command leaves the rest of the page working).
  renderFilters();
  renderLimits();
  loadLimits();
  await refresh();
  // Debug runs (--debug-settings): the page is up.
  if (info.debug) {
    invoke("debug_report", { report: { settings: true, hotkey: info.hotkey, openAtLogin: info.openAtLogin,
                                       canOpenAtLogin: info.canOpenAtLogin, folders: info.folders } }).catch(() => {});
  }
  const asked = new URLSearchParams(location.search).get("tab");   // dev snapshots: ?tab=folders
  showTab(asked || "general");
}

start();
