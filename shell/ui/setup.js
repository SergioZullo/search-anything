// RayDex's setup window: what to search and the shortcut, with the model downloading in the background from the moment
// it opens (the shell starts that), as the Mac app's onboarding does. The folders list starts empty: the person adds each
// folder with the picker, and nothing is searched until a folder is added. A folder is looked at (what it holds, and how long its first pass
// takes: `digup estimate`; the times once the helper has timed this computer with the model) only once it is checked, never
// before: macOS asks the person's leave the first time a protected folder is read, and it must ask only for what was chosen,
// when it was chosen. Checked folders open to their subfolders. Indexing starts as the folders step is left; the last step shows it going (the download, then the
// files, with the time left) until Done opens the window. Choose Folders… later is the folders step alone, with Save.
// `?code`: the folders step for code search (Settings → Code → Add Folders…, as the Mac app's code folder list): folders
// with code, each with the time its code takes to read and its index's size, open to their repositories.
"use strict";

const tauri = window.__TAURI__;
const invoke = (command, args) => tauri.core.invoke(command, args);
const isMac = /Mac/.test(navigator.platform);
const isWindows = /Win/.test(navigator.platform);
// A first launch that is given code folders (`codeOffered`, dev runs only) also asks about code search, after the folders.
let PAGES = ["welcome", "folders", "shortcut", "ready"];
const SHORT_LIST = 6;   // subfolders shown before "Show N more"
const CHEVRON = '<svg viewBox="0 0 24 24"><path d="M9 5.5 L15.5 12 L9 18.5"/></svg>';

const $ = (id) => document.getElementById(id);
let page = 0;
let firstTime = true;
// Each step's estimates start when its page shows, so a first launch looks at nothing before the Welcome page said
// it would (Choose Folders… later opens on the folders page, and starts at once).
let estimatesStarted = false;
let codeEstimatesStarted = false;
let info = { offered: [], chosen: [], skipped: [], hotkey: "", model: { state: "checking" }, state: {}, auto: false };
const codeMode = new URLSearchParams(location.search).has("code");

// MARK: Paths
// The helper reports folders with forward slashes; on Windows the shell gives them with backslashes, and case doesn't
// matter. Folders are kept as the helper spells them and handed back as the system does.

function canon(path) { return (path || "").replaceAll("\\", "/").replace(/(.)\/+$/, "$1"); }
function key(path) { return isWindows ? canon(path).toLowerCase() : canon(path); }
function same(a, b) { return key(a) === key(b); }
function inside(path, folder) { return key(path).startsWith(key(folder) + "/"); }
function parentOf(path) { const c = canon(path); return c.slice(0, c.lastIndexOf("/")) || c; }
function native(path) { return isWindows ? canon(path).replaceAll("/", "\\") : canon(path); }
function nameOf(path) { return canon(path).split("/").filter(Boolean).pop() || path; }
function unique(paths) { return paths.filter((path, index) => paths.findIndex((other) => same(other, path)) === index); }
// Folders the crawl never enters from above (the engine's Rules.skippedFolderNames), with hidden and .noindex ones.
const UNWALKED = new Set(["node_modules", "bower_components", "venv", "site-packages", "__pycache__", "DerivedData", "Pods", "Carthage"]);
/// Whether a walk of `folder` gets to `path`: inside it, with no hidden, .noindex or developer folder on the way. Chosen
/// on their own those are read whole, so a choice of one inside a chosen folder stands (the engine's FolderSelection).
function reaches(path, folder) {
  if (!inside(path, folder)) return false;
  return !canon(path).slice(canon(folder).length + 1).split("/")
    .some((part) => part.startsWith(".") || part.endsWith(".noindex") || UNWALKED.has(part));
}

// MARK: The selection (the engine's FolderSelection): chosen folders, minus the folders skipped inside them

function makeSelection() {
  return {
  chosen: [],
  skipped: [],
  isSearched(path) {
    return this.chosen.some((folder) => (same(path, folder) || reaches(path, folder))
      && !this.skipped.some((skip) => inside(skip, folder) && (same(path, skip) || inside(path, skip))));
  },
  /// A folder's checkbox: mixed when some of its subfolders are skipped (it's searched) or chosen (it isn't).
  mark(folder) {
    if (this.isSearched(folder)) {
      return this.skipped.some((skip) => same(parentOf(skip), folder) && !this.isSearched(skip)) ? "mixed" : "on";
    }
    return this.chosen.some((chosen) => same(parentOf(chosen), folder)) ? "mixed" : "off";
  },
  /// A folder and its subfolders: all of it, or none of it.
  setFolder(folder, on) {
    this.skipped = this.skipped.filter((skip) => !same(parentOf(skip), folder));
    this.chosen = this.chosen.filter((chosen) => !same(parentOf(chosen), folder));
    this.setSubfolder(folder, on);
  },
  setSubfolder(folder, on) {
    if (on) {
      this.skipped = this.skipped.filter((skip) => !same(skip, folder));
      if (!this.isSearched(folder)) this.chosen.push(folder);
    } else {
      this.chosen = this.chosen.filter((chosen) => !same(chosen, folder));
      if (this.isSearched(folder)) this.skipped.push(folder);
    }
  },
  /// What the indexer gets: the chosen folders, without those another one already searches whole.
  folders() {
    const all = unique(this.chosen);
    return all.filter((folder) => !all.some((other) => !same(other, folder) && reaches(folder, other)
      && !this.skipped.some((skip) => inside(skip, other) && (same(folder, skip) || inside(folder, skip)))));
  },
  /// The skips that leave something out (inside a folder that's searched).
  skips() {
    const folders = this.folders();
    return unique(this.skipped).filter((skip) => folders.some((folder) => inside(skip, folder)));
  },
  };
}

// MARK: Folders

/// A list of folders on the folders step: the ordinary ones, or (first setup, "Add Code Folders…") the code ones, which
/// the helper looks at as code (`estimate` with `code`). `code` lists show time, index size and repositories.
function newList(code, listId) {
  return {
    code,
    listId,
    rows: [],                    // the folders listed, as the helper spells them
    estimates: new Map(),        // key(folder) → the helper's estimate of it
    open: new Set(),             // key(folder) of folders showing their subfolders
    showAll: new Set(),          // … showing all of them
    asked: new Set(),            // key(folder) of folders the helper was asked about (only ever checked ones)
    access: new Map(),           // key(folder) → the shell's look at a folder the helper couldn't read (folders_access)
    selection: makeSelection(),
    calibrated: false,           // the times are this computer's (timed with the model, or measured by indexing)
    estimating: 0,
  };
}
const main = newList(codeMode, "folder-list");
let codeSaved = false;           // this window has saved code folders (so an emptied list must be saved too)
let codeList = null;             // first setup only: the code folders added on the folders step
const lists = () => (codeList ? [main, codeList] : [main]);

function addRow(list, path) {
  if (list.rows.some((row) => same(row, path))) return;
  list.rows.push(canon(path));
}

/// The helper's look at these folders (one answer per folder, with its subfolders), or again for all of them once
/// this computer has been timed.
async function estimate(list, paths) {
  if (!paths.length) return;
  for (const path of paths) list.asked.add(key(path));
  list.estimating += 1;
  renderFolders(list);
  try {
    const answers = await invoke("estimate", { folders: paths.map(native), code: list.code });
    for (const answer of answers) {
      list.estimates.set(key(answer.folder), answer);
      if (answer.readable !== false) list.calibrated = answer.calibrated !== false;
    }
    await lookAtRefused(list, answers.filter((answer) => answer.readable === false).map((answer) => answer.folder));
    for (const path of paths) {
      if (!list.estimates.has(key(path))) list.estimates.set(key(path), { folder: path, failed: true, files: {}, seconds: 0 });
    }
  } catch {
    for (const path of paths) list.estimates.set(key(path), { folder: path, failed: true, files: {}, seconds: 0 });
  }
  list.estimating -= 1;
  renderFolders(list);
}

/// Why the helper couldn't read these folders (checked ones): the system refusing, or the folder gone.
async function lookAtRefused(list, folders) {
  if (!folders.length) return;
  try {
    for (const report of await invoke("folders_access", { folders: folders.map(native) })) list.access.set(key(report.folder), report);
  } catch {
    // They show as "Can't read it".
  }
}

/// Looks at the folders that are checked and not looked at yet (a click on a checkbox, or the page opening on folders
/// already chosen). A folder that isn't checked is not opened.
function lookAtChosen(list) {
  const wanted = foldersToLookAt(list.rows, (row) => list.selection.isSearched(row), (row) => list.asked.has(key(row)));
  if (wanted.length) estimate(list, wanted);
}

/// What a folder adds as checked now: all of it but its unchecked subfolders, or just its checked ones.
function partOf(list, row) {
  const { selection, rows } = list;
  const answer = list.estimates.get(key(row));
  const part = { seconds: 0, later: 0, bytes: 0, files: {}, kinds: {} };
  if (!answer) return null;
  const add = (estimate, sign) => {
    part.seconds += sign * (estimate.seconds || 0);
    part.bytes += sign * (estimate.bytes || 0);
    part.later += sign * (estimate.later_seconds || 0);
    for (const [kind, count] of Object.entries(estimate.files || {})) part.files[kind] = (part.files[kind] || 0) + sign * count;
    for (const [kind, seconds] of Object.entries(estimate.kind_seconds || {})) {
      part.kinds[kind] = (part.kinds[kind] || 0) + sign * seconds;
    }
  };
  const subfolders = answer.subfolders || [];
  if (!selection.isSearched(row)) {
    for (const subfolder of subfolders) if (selection.isSearched(subfolder.folder)) add(subfolder, 1);
    return part;
  }
  // Inside another listed folder that searches it: counted there.
  if (rows.some((other) => !same(other, row) && inside(row, other) && selection.isSearched(other))) return part;
  add(answer, 1);
  for (const subfolder of subfolders) if (!selection.isSearched(subfolder.folder)) add(subfolder, -1);
  return part;
}

/// The whole selection: files and seconds by kind, and the first pass and the rest of long files.
function selectionPart(list) {
  const total = { seconds: 0, later: 0, bytes: 0, files: {}, kinds: {} };
  for (const row of list.rows) {
    const part = partOf(list, row);
    if (!part) continue;
    total.seconds += Math.max(0, part.seconds);
    total.bytes += Math.max(0, part.bytes);
    total.later += Math.max(0, part.later);
    for (const [kind, count] of Object.entries(part.files)) total.files[kind] = (total.files[kind] || 0) + Math.max(0, count);
    for (const [kind, seconds] of Object.entries(part.kinds)) total.kinds[kind] = (total.kinds[kind] || 0) + Math.max(0, seconds);
  }
  return total;
}

/// What everything chosen comes to, ordinary and code folders together: for the time left while indexing, which counts
/// the code files too. The code's seconds are put under the "code" kind when the helper gave none by kind.
function totalPart() {
  const total = selectionPart(main);
  if (!codeList) return total;
  const code = selectionPart(codeList);
  total.seconds += code.seconds;
  total.later += code.later;
  total.bytes += code.bytes;
  for (const [kind, count] of Object.entries(code.files)) total.files[kind] = (total.files[kind] || 0) + count;
  const kinds = Object.keys(code.kinds).length ? code.kinds : { code: code.seconds };
  for (const [kind, seconds] of Object.entries(kinds)) total.kinds[kind] = (total.kinds[kind] || 0) + seconds;
  return total;
}

function renderFolders(list) {
  const element_ = $(list.listId);
  const scroll = element_.closest("main").scrollTop;
  element_.replaceChildren(...list.rows.map((row) => folderBox(list, row)));
  if (list === main && list.code && !list.rows.length) element_.append(element("p", "note", "Add the folders that hold your code."));
  else if (!list.rows.length && list === main) element_.append(element("p", "note", "No folders yet. Add the ones to search."));
  element_.closest("main").scrollTop = scroll;
  if (list === codeList) $("code-folders").hidden = !list.rows.length;   // no heading over nothing
  renderFooter();
  if (estimatesStarted) lookAtChosen(list);
}

function folderBox(list, row) {
  const { selection } = list;
  const answer = list.estimates.get(key(row));
  const mark = selection.mark(row);
  const subfolders = answer?.subfolders || [];
  const isOpen = list.open.has(key(row)) && subfolders.length > 0;
  const box = element("div", "folder-box" + (mark === "off" ? " off" : ""));
  const header = element("div", "folder");
  const disclosure = element("button", "disclosure" + (isOpen ? " open" : ""));
  disclosure.innerHTML = CHEVRON;
  disclosure.disabled = !subfolders.length;
  disclosure.title = isOpen ? "Hide its subfolders" : "Choose among its subfolders";
  disclosure.onclick = (event) => {
    event.stopPropagation();
    if (list.open.has(key(row))) list.open.delete(key(row)); else list.open.add(key(row));
    renderFolders(list);
  };
  const check = checkbox(mark, () => {
    selection.setFolder(row, mark !== "on");
    renderFolders(list);
  });
  const text = element("div", "text");
  text.append(element("div", "name", nameOf(row)));
  // Unchecked, a folder shows all it holds (what checking it would take); else what's searched of it.
  const part = mark === "off" ? wholePart(answer) : partOf(list, row);
  if (answer?.failed) text.append(element("div", "counts", "Couldn't look inside it; it can still be searched."));
  else if (answer?.readable === false) {
    const why = list.access.get(key(row));
    text.append(element("div", "counts problem", why?.state === "refused" ? REFUSED_TEXT : "Can't read it"));
  }
  else if (part && Object.values(part.files).some((count) => count > 0)) text.append(element("div", "counts", countsText(part.files, list.code)));
  else text.append(element("div", "path", answer ? (Object.keys(answer.files || {}).length ? "Nothing to search in the subfolders checked" : list.code ? "No code here" : "Nothing RayDex searches in it") : native(row)));
  header.append(disclosure, check, text);
  if (answer && !answer.failed && answer.readable !== false && list.calibrated) header.append(timeOf(part, mark === "off", false, list.code));
  else if (answer?.readable === false && list.access.get(key(row))?.pane) {
    const allow = element("button", "allow", "Open Privacy Settings");
    allow.onclick = (event) => {
      event.stopPropagation();
      invoke("open_privacy_settings", { folder: native(row) }).catch(() => {});
    };
    header.append(allow);
  }
  else if (!answer && list.asked.has(key(row))) header.append(element("div", "time", "…"));
  header.onclick = (event) => {
    if (event.target.closest("button, input")) return;
    selection.setFolder(row, mark !== "on");
    renderFolders(list);
  };
  box.append(header);
  if (isOpen) {
    const sub = element("div", "subfolders");
    const all = list.showAll.has(key(row));
    for (const subfolder of all ? subfolders : subfolders.slice(0, SHORT_LIST)) sub.append(subfolderRow(list, subfolder));
    if (!all && subfolders.length > SHORT_LIST) {
      const more = element("button", "more", `Show ${subfolders.length - SHORT_LIST} more`);
      more.onclick = () => { list.showAll.add(key(row)); renderFolders(list); };
      sub.append(more);
    }
    box.append(sub);
  }
  return box;
}

function wholePart(answer) {
  return answer ? { seconds: answer.seconds || 0, later: answer.later_seconds || 0, bytes: answer.bytes || 0,
                    files: answer.files || {} } : null;
}

function subfolderRow(list, subfolder) {
  const on = list.selection.isSearched(subfolder.folder);
  const item = element("div", "subfolder" + (on ? "" : " off"));
  const toggle = () => {
    list.selection.setSubfolder(subfolder.folder, !on);
    renderFolders(list);
  };
  const counts = countsText(subfolder.files || {}, list.code) + (list.code && subfolder.bytes ? ` · ${roughBytes(subfolder.bytes)}` : "");
  item.append(checkbox(on ? "on" : "off", toggle), element("span", "name", nameOf(subfolder.folder)),
              element("span", "counts", counts));
  if (list.calibrated) item.append(timeOf({ seconds: subfolder.seconds, later: subfolder.later_seconds }, !on, true, list.code));
  item.onclick = (event) => { if (!event.target.closest("input")) toggle(); };
  return item;
}

function checkbox(mark, action) {
  const box = document.createElement("input");
  box.type = "checkbox";
  box.checked = mark === "on";
  box.indeterminate = mark === "mixed";
  box.onclick = (event) => {
    event.preventDefault();   // the selection decides what it shows
    action();
  };
  return box;
}

/// "about 4 min" (and "+ 2 min later" for the rest of long files).
function timeOf(part, quiet, small, code) {
  const time = element("div", "time");
  const seconds = part?.seconds || 0;
  time.textContent = seconds < 1 ? (small ? "" : "—") : `about ${roughDuration(seconds)}`;
  if (code) {
    if (!small && (part?.bytes || 0) > 0) time.append(element("small", "", roughBytes(part.bytes)));
    time.title = "How long reading this code takes, once, and about how much room its index needs. After that, only "
      + "what changes is read again.";
  } else {
    if (!small && (part?.later || 0) >= 30) time.append(element("small", "", `+ ${roughDuration(part.later)} later`));
    time.title = "How long the first pass takes on this computer. Long PDFs and documents get their first pages in it, "
      + "and the rest afterwards.";
  }
  if (quiet) time.classList.add("quiet");
  return time;
}

/// "1,204 pictures · 37 PDFs · 12 documents · 3 videos"
function countsText(files, code) {
  const part = (count, one, many) => (count > 0 ? `${count.toLocaleString()} ${count === 1 ? one : many}` : null);
  if (code) return part(files.code, "file of code", "files of code") || "No code here";
  return [
    part((files.image || 0) + (files.screenshot || 0), "picture", "pictures"),
    part(files.pdf, "PDF", "PDFs"),
    part(files.doc, "document", "documents"),
    part(files.audio, "recording", "recordings"),
    part(files.video, "video", "videos"),
  ].filter(Boolean).join(" · ") || "Nothing RayDex searches in it";
}

/// "360 KB", "12 MB": an index's size, roughly.
function roughBytes(count) {
  if (count < 1e6) return `${Math.max(1, Math.round(count / 1e3))} KB`;
  if (count < 1e9) return `${Math.round(count / 1e6)} MB`;
  return `${(count / 1e9).toFixed(1)} GB`;
}

/// "45 s", "4 min", "1.5 h": the precision an estimate deserves (the Mac app's roughDuration).
function roughDuration(seconds) {
  if (seconds < 90) return `${Math.round(seconds)} s`;
  if (seconds < 5400) return `${Math.round(seconds / 60)} min`;
  return `${(seconds / 3600).toFixed(1)} h`;
}

/// The picker's folders go to `list`, checked (folders-core.js addPickedFolders).
async function addFrom(list) {
  const picked = await invoke("pick_folders", { code: list.code });
  addPickedFolders({ rows: list.rows, open: list.open, selection: list.selection }, picked,
                   { canon, same, inside, parentOf, key });
  renderFolders(list);   // looks at what was just chosen (lookAtChosen)
}

$("add-folder").addEventListener("click", () => addFrom(main));
$("add-code-folder").addEventListener("click", () => addFrom(codeList));

// MARK: The code step (a first launch that finds folders with code)

const codeChosen = new Set();
const codeEstimates = new Map();
const codeAsked = new Set();     // key(folder) of code folders the helper was asked about (only checked ones)

function renderCode() {
  const list = $("code-list");
  list.replaceChildren(...codeOffers().map((folder) => {
    const on = codeChosen.has(folder);
    const box = element("div", "folder-box" + (on ? "" : " off"));
    const row = element("div", "folder");
    const toggle = () => {
      if (on) codeChosen.delete(folder); else codeChosen.add(folder);
      renderCode();
      estimateCode();   // what was just checked
    };
    const text = element("div", "text");
    text.append(element("div", "name", nameOf(folder)));
    const answer = codeEstimates.get(key(folder));
    text.append(element("div", "counts", answer ? (answer.files?.code ? `${answer.files.code.toLocaleString()} files of code`
      : "No code here") : native(folder)));
    row.append(checkbox(on ? "on" : "off", toggle), text);
    if (answer?.files?.code) {
      const time = element("div", "time" + (on ? "" : " quiet"),
                           answer.seconds < 1 ? "under a second" : `about ${roughDuration(answer.seconds)}`);
      if (answer.bytes > 0) time.append(element("small", "", roughBytes(answer.bytes)));
      row.append(time);
    } else if (!answer && codeAsked.has(key(folder))) {
      row.append(element("div", "time", "…"));
    }
    row.onclick = (event) => { if (!event.target.closest("input")) toggle(); };
    box.append(row);
    return box;
  }));
  renderFooter();
}

/// Looks at the code folders that are checked and not looked at yet; one that isn't checked is not opened.
async function estimateCode() {
  const wanted = foldersToLookAt(codeOffers(), (folder) => codeChosen.has(folder), (folder) => codeAsked.has(key(folder)));
  if (!wanted.length) return;
  for (const folder of wanted) codeAsked.add(key(folder));
  if (PAGES[page] === "code") renderCode();
  try {
    const answers = await invoke("estimate", { folders: wanted.map(native), code: true });
    for (const answer of answers) codeEstimates.set(key(answer.folder), answer);
  } catch {
    // The folders show without their times.
  }
  if (PAGES[page] === "code") renderCode();
}

// MARK: Pages

function render() {
  PAGES.forEach((name, index) => { $(name).hidden = index !== page; });
  $("back").hidden = firstTime ? page === 0 || page === PAGES.length - 1 : false;
  $("back").textContent = firstTime ? "Back" : "Cancel";
  $("model").hidden = codeMode || page === 0 || page === PAGES.length - 1;
  renderFooter();
  if (PAGES[page] === "ready") renderProgress();
  if (PAGES[page] === "code") renderCode();
  if (PAGES[page] === "folders" && !estimatesStarted) {
    estimatesStarted = true;
    for (const list of lists()) renderFolders(list);   // lists the folders, and looks at those already chosen (none, on a first launch)
  }
  if (PAGES[page] === "code" && !codeEstimatesStarted) {
    codeEstimatesStarted = true;
    estimateCode();
  }
}

function renderFooter() {
  // The button follows the choice: it waits for a folder, and says "Start indexing" once there is one.
  // Code folders count: someone who only has code to search can go on with just those.
  const searched = lists().reduce((sum, list) => sum + list.selection.folders().length, 0);
  const step = foldersStep({ firstTime, searched, last: page === PAGES.length - 1 });
  const onFolders = PAGES[page] === "folders";
  $("next").disabled = onFolders && step.disabled;
  $("next").textContent = !firstTime || onFolders || page === PAGES.length - 1 ? step.label : "Continue";
  let summary = "";
  if (PAGES[page] === "folders") {
    if (!searched) summary = HINT_NO_FOLDER;
    else if (lists().some((list) => list.estimating > 0
      || list.rows.some((row) => list.selection.isSearched(row) && !list.estimates.has(key(row))))) summary = "Looking at your folders…";
    // Turning code search on: what reading the code takes, and its index.
    else if (codeMode && !info.chosen.length) {
      const total = selectionPart(main);
      summary = main.calibrated ? `About ${roughDuration(total.seconds)} to read, an index of about ${roughBytes(total.bytes)}` : "";
    }
    // Later (Choose Folders…) the folders searched already aren't read again: no first pass to tell.
    else if (!firstTime) summary = "";
    else if (main.calibrated || codeList?.calibrated) summary = firstPassSummary();
    else summary = "Times show once RayDex has timed this computer";
  }
  if (PAGES[page] === "code") {
    const chosen = [...codeChosen].map((folder) => codeEstimates.get(key(folder))).filter(Boolean);
    const seconds = chosen.reduce((sum, answer) => sum + (answer.seconds || 0), 0);
    const size = chosen.reduce((sum, answer) => sum + (answer.bytes || 0), 0);
    summary = !codeChosen.size ? "Code search stays off for now"
      : `Reading the code: about ${roughDuration(Math.max(1, seconds))}, an index of about ${roughBytes(size)}`;
  }
  $("summary").textContent = summary;
}

/// The first pass of the ordinary folders, and the reading of the code folders when there are some, as the code list
/// says it (the code is read apart, into its own index).
function firstPassSummary() {
  const parts = [];
  if (main.selection.folders().length) parts.push(`First pass: about ${roughDuration(selectionPart(main).seconds)}`);
  if (codeList?.selection.folders().length) {
    const code = selectionPart(codeList);
    parts.push(`Code: about ${roughDuration(code.seconds)}, an index of about ${roughBytes(code.bytes)}`);
  }
  return parts.join(" · ");
}

/// The "Search your code too?" step has something to ask only for repositories the code folders don't already hold.
function codeOffers() {
  const added = codeList ? codeList.selection.folders() : [];
  return remainingCodeOffers(info.codeOffered || [], added, { canon, same, inside, parentOf, key });
}

/// Moves to the next or previous step, passing over the code step when it has nothing to offer.
function go(step) {
  page += step;
  while (PAGES[page] === "code" && !codeOffers().length) page += step;
}

$("next").addEventListener("click", async () => {
  const name = PAGES[page];
  if (name === "folders") {
    $("next").disabled = true;
    try {
      // Indexing starts now (once the model is in), while the rest of setup goes on.
      // The ordinary folders first, then the code folders (a first setup that added some).
      const apply = (list) => ({ folders: list.selection.folders().map(native), skipped: list.selection.skips().map(native) });
      if (codeMode) await invoke("set_code_folders", apply(main));
      else {
        const code = codeList ? apply(codeList) : { folders: [], skipped: [] };
        await runCommands(invoke, folderCommands({ folders: apply(main).folders, skipped: apply(main).skipped,
                                                   codeFolders: code.folders, codeSkipped: code.skipped, codeSaved }));
        codeSaved = code.folders.length > 0;
      }
    } catch (error) {
      $("summary").textContent = String(error);
      $("next").disabled = false;
      return;
    }
    if (!firstTime) {
      invoke("close_window").catch(() => {});
      return;
    }
  }
  if (name === "code") {
    const added = codeList ? codeList.selection.folders() : [];
    const offered = codeOffers();
    const folders = codeStepFolders(added, [...codeChosen].filter((folder) => offered.includes(folder)), { same });
    if (folders.length > added.length) {
      $("next").disabled = true;
      try {
        // It sets the whole list: the code folders added on the folders step stay, with their skips.
        await invoke("set_code_folders", { folders: folders.map(native), skipped: codeList ? codeList.selection.skips().map(native) : [] });
        codeSaved = true;
      } catch (error) {
        $("summary").textContent = String(error);
        $("next").disabled = false;
        return;
      }
    }
  }
  if (name === "ready") {
    $("next").disabled = true;
    try {
      await invoke("finish_setup");
    } catch (error) {
      $("progress-note").textContent = String(error);
      $("next").disabled = false;
    }
    return;
  }
  go(1);
  render();
});

$("back").addEventListener("click", () => {
  if (!firstTime) {
    invoke("close_window").catch(() => {});
    return;
  }
  go(-1);
  page = Math.max(0, page);
  render();
});

/// Debug runs (--debug-setup): every offered folder, every page, then Done.
async function clickThrough() {
  while (page < PAGES.length - 1) {
    if ($("next").disabled && PAGES[page] === "folders") return;   // nothing chosen (--roots gave none): it waits for a person
    $("next").click();
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  $("next").click();
}

// MARK: The last step: the download, then indexing, as it goes

const progress = {
  state: {},                 // the shell's snapshot (status.rs)
  model: { state: "checking" },
  samples: [],               // the download: [time, bytes], the last few seconds of them
  pass: null,                // this indexing pass: {start, done: {kind: n}, total, doneFiles}
  rest: null,                // the rest of long files: {done, total, files}
};

function renderProgress() {
  const { state, model } = progress;
  const what = $("progress-what"), left = $("progress-left"), bar = $("bar"), fill = $("bar-fill");
  let fraction = null, busy = false, done = false, label = "", time = "", note = "";
  if (model.state === "downloading") {
    label = "Downloading the model";
    fraction = model.total ? model.bytes / model.total : 0;
    const rate = downloadRate();
    time = `${Math.floor(fraction * 100)}%` + (rate > 0 && model.total ? ` · about ${roughDuration((model.total - model.bytes) / rate)} left` : "");
    note = "865 MB, once. RayDex starts reading your files when it's in; until then, search finds files by name.";
    if (model.problem) note = `${model.problem}; trying again.`;
  } else if (model.state === "waiting") {
    label = "Waiting for the network to download the model";
    busy = true;
  } else if (model.state === "failed") {
    label = "The model couldn't download";
    note = model.message || "";
  } else if (state.measuring) {
    label = "Checking this computer's speed";
    busy = true;
    note = "RayDex times its model on this computer once, to tell how long indexing takes here.";
  } else if (state.activity === "indexing" && state.indexing) {
    const { done: count, total } = state.indexing;
    // Every file read and the pass not over: the footer's words, and a bar that isn't full.
    const over = total > 0 && count >= total;
    label = over ? (state.line || "Finishing up…") : "Reading your files";
    fraction = total ? Math.min(0.99, count / total) : 0;
    const seconds = over ? null : timeLeft();
    time = over ? "" : `${count.toLocaleString()} of ${total.toLocaleString()}` + (seconds != null ? ` · ${leftText(seconds)}` : "");
    note = "You can search right away: results fill in as RayDex reads your files, newest first.";
  } else if (state.activity === "finishing" && progress.rest) {
    const { done: count, total, files } = progress.rest;
    label = `Reading the rest of ${files.toLocaleString()} long ${files === 1 ? "file" : "files"}`;
    fraction = total ? count / total : 0;
    const later = selectionPart(main).later, pace = progress.pace || 1;
    time = `${Math.floor(fraction * 100)}%` + (later > 0 ? ` · ${leftText(later * (1 - fraction) * pace)}` : "");
    note = "Everything is searchable; long PDFs and documents are being read past their first pages.";
  } else if (state.activity === "adding") {
    ({ label, fraction, time, note } = addingView(state));
  } else if (state.activity === "idle" || (state.activity === "starting" && state.searchable > 0 && !state.pending)) {
    label = state.searchable ? `${state.searchable.toLocaleString()} ${state.searchable === 1 ? "file" : "files"} indexed` : "Up to date";
    done = true;
    note = "Search from the window, or press the shortcut in any app.";
  } else if (state.activity === "failed") {
    label = state.line || "Indexing stopped";
  } else {
    label = "Looking at your folders";
    busy = true;
  }
  what.textContent = label;
  left.textContent = time;
  bar.className = "bar" + (busy ? " busy" : "") + (done ? " done" : "");
  fill.style.width = busy || done ? "" : `${Math.round(100 * Math.max(0, Math.min(1, fraction ?? 0)))}%`;
  $("progress-note").textContent = note;
}

/// The download's bytes a second over the last few seconds.
function downloadRate() {
  const samples = progress.samples;
  if (samples.length < 2) return 0;
  const [firstTime, firstBytes] = samples[0], [lastTime, lastBytes] = samples[samples.length - 1];
  return lastTime > firstTime ? (lastBytes - firstBytes) / ((lastTime - firstTime) / 1000) : 0;
}

/// Seconds left in this pass: what's still to come of each kind, at its estimated cost, at the pace this computer
/// has kept so far (the estimate's times are this computer's once it's timed; the pace corrects the rest).
function timeLeft() {
  const pass = progress.pass, state = progress.state;
  if (!pass || !state.indexing) return null;
  const part = totalPart();
  let remaining = 0, doneWork = 0, remainingFiles = 0;
  for (const [kind, files] of Object.entries(part.files)) {
    const perFile = files > 0 ? (part.kinds[kind] || 0) / files : 0;
    const done = pass.done[kind] || 0;
    remaining += Math.max(0, files - done) * perFile;
    remainingFiles += Math.max(0, files - done);
    doneWork += Math.min(done, files) * perFile;
  }
  // The pass's own count of what's left (some files aren't read: too small, or skipped) scales what's still to come.
  const left = Math.max(0, state.indexing.total - state.indexing.done);
  if (remainingFiles > 0) remaining *= left / remainingFiles;
  const elapsed = (Date.now() - pass.start) / 1000;
  const sure = doneWork >= 3 || elapsed >= 15;
  if (sure && doneWork > 0) progress.pace = Math.max(0.05, Math.min(500, elapsed / doneWork));
  if (!sure && !main.calibrated) return null;
  return remaining * (sure ? progress.pace : 1);
}

function leftText(seconds) {
  return seconds < 60 ? "less than a minute left" : `about ${roughDuration(seconds)} left`;
}

tauri.event.listen("state", ({ payload }) => {
  progress.state = payload;
  if (PAGES[page] === "ready") renderProgress();
});

tauri.event.listen("helper", ({ payload }) => {
  const { from, event } = payload;
  if (from !== "index") return;
  // The code index counts apart: its files are tallied as "code", with a count of their own.
  const side = event.code ? "code" : "main";
  const fresh = () => ({ start: Date.now(), done: {}, doneFiles: { main: 0, code: 0 } });
  if (event.event === "sync" && event.new > 0 && !event.code) {
    progress.pass = fresh();
  } else if (event.event === "file") {
    // A pass starts over when its count does (the backfill after new files, a later sync).
    if (!progress.pass || event.done < progress.pass.doneFiles[side]) progress.pass = fresh();
    const kind = event.code ? "code" : event.kind;
    progress.pass.done[kind] = (progress.pass.done[kind] || 0) + 1;
    progress.pass.doneFiles[side] = event.done;
  } else if (event.event === "rest" && !event.code) {
    progress.rest = { done: event.done, total: event.total, files: event.files };
  }
});

// The model for the footer, and the download's pace.
function showModel(model) {
  progress.model = model;
  if (model.state === "downloading" && model.bytes != null) {
    progress.samples.push([Date.now(), model.bytes]);
    while (progress.samples.length > 2 && Date.now() - progress.samples[0][0] > 8000) progress.samples.shift();
  }
  const megabytes = (bytes) => Math.round(bytes / 1e6).toLocaleString();
  const lines = {
    checking: "Checking the model…",
    waiting: "Waiting for the network to download the model",
    ready: "Model ready",
    failed: `The model couldn't download: ${model.message || "unknown error"}`,
  };
  let text = lines[model.state] || "";
  if (model.state === "downloading") {
    text = model.total
      ? `Downloading the model · ${Math.floor((100 * model.bytes) / model.total)}% of ${megabytes(model.total)} MB`
      : "Downloading the model…";
    if (model.problem) text += ` (${model.problem}, trying again)`;
  }
  $("model").textContent = text;
  if (PAGES[page] === "ready") renderProgress();
}

// This computer was timed: the folders' times are its own now.
tauri.event.listen("speed", () => {
  if (estimatesStarted) {
    for (const list of lists()) if (list.rows.length) estimate(list, list.rows.filter((row) => list.asked.has(key(row))));
  }
});

// MARK: The shortcut

function showKeys(hotkey) {
  const keys = isMac ? [...hotkey.replace(/[^⌃⌥⇧⌘]/g, "")].concat(hotkey.replace(/[⌃⌥⇧⌘]/g, "")) : hotkey.split("+");
  $("keys").replaceChildren(...keys.filter(Boolean).map((key) => element("span", "key", key)));
  $("reveal-key").textContent = isMac ? "⌘↩" : "Ctrl+↩";
  $("reveal-text").textContent = isMac ? "shows it in Finder" : isWindows ? "shows it in Explorer" : "shows it in its folder";
}

/// Where the shortcut lives on a desktop that keeps it itself (GNOME, KDE), or the command to give it (other Wayland
/// desktops).
function showShortcut(shortcut) {
  const notes = {
    gnome: "RayDex adds it to GNOME's keyboard shortcuts. To change it later: Settings → Keyboard → View and Customize " +
      "Shortcuts → Custom Shortcuts.",
    kde: "RayDex adds it to KDE's shortcuts. To change it later: System Settings → Shortcuts → RayDex.",
    by_hand: "This desktop doesn't let apps set their own shortcuts. To open the panel with one, add a shortcut in " +
      "its keyboard settings that runs:",
  };
  const note = notes[shortcut?.method];
  $("shortcut-note").hidden = !note;
  $("shortcut-note").textContent = note || "";
  $("shortcut-command").hidden = shortcut?.method !== "by_hand";
  $("shortcut-command").textContent = shortcut?.command || "";
  $("change-shortcut").hidden = shortcut?.method !== "grab";
}

// Where RayDex grabs the shortcut itself (Windows, X11), it can be changed here (shortcut.js).
$("change-shortcut").addEventListener("click", () => {
  $("change-shortcut").hidden = true;
  $("recording").hidden = false;
  recordShortcut((text) => { $("recording").textContent = text; }, (shown, problem) => {
    if (shown) showKeys(shown);
    $("recording").textContent = problem || "";
    $("recording").hidden = !problem;
    $("change-shortcut").hidden = false;
  });
});

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

async function start() {
  info = await invoke(codeMode ? "code_setup_info" : "setup_info");
  firstTime = !info.setUp;
  // First setup: code folders can be added on the folders step, apart from the ordinary ones.
  if (firstTime && !codeMode) {
    codeList = newList(true, "code-folder-list");
    // A first setup interrupted earlier may have saved code folders: they start checked, and what is saved next keeps them.
    const saved = info.saved || {};
    for (const path of saved.codeChosen || []) addRow(codeList, path);
    codeList.selection.chosen = (saved.codeChosen || []).map(canon);
    codeList.selection.skipped = (saved.codeSkipped || []).map(canon);
    for (const row of codeList.rows) {
      if ([...codeList.selection.chosen, ...codeList.selection.skipped].some((path) => same(parentOf(path), row))) codeList.open.add(key(row));
    }
    codeSaved = codeList.selection.chosen.length > 0;
  }
  $("code-folders").hidden = true;
  $("add-code-folder").hidden = $("code-note").hidden = !codeList;
  if (firstTime && info.codeOffered?.length) PAGES = ["welcome", "folders", "code", "shortcut", "ready"];
  if (codeMode) {
    $("folders").querySelector("h2").textContent = "Which code should be searched?";
    $("folders-subtitle").textContent = "Pick the folders with your code, and open one to leave out some of its "
      + "repositories. RayDex reads what git keeps (not dependencies or build output) into an index of its own, so "
      + "code shows up only when you search for code.";
  }
  progress.state = info.state || {};
  // Nothing is suggested: the folders listed are the ones added before (a chosen subfolder of a folder listed shows inside
  // it), and a dev run's `--offer` ones. Only what was chosen before is checked: on a first launch nothing is, and nothing
  // is searched (or opened to count) until the person adds a folder. A dev run's `--roots` are the folders chosen.
  for (const path of info.offered) addRow(main, path);
  for (const path of info.chosen) if (!main.rows.some((row) => same(row, path) || same(row, parentOf(path)))) addRow(main, path);
  main.selection.chosen = info.chosen.map(canon);
  main.selection.skipped = (info.skipped || []).map(canon);
  // A folder with some of its subfolders chosen or skipped starts open, so it shows which.
  for (const row of main.rows) {
    if ([...main.selection.chosen, ...main.selection.skipped].some((path) => same(parentOf(path), row))) main.open.add(key(row));
  }
  if (!codeMode) {
    showModel(info.model);
    tauri.event.listen("model", ({ payload }) => showModel(payload));
    showKeys(info.hotkey);
    showShortcut(info.shortcut);
  }
  if (!firstTime) page = 1;   // Choose Folders…: the folders, with Save
  const wanted = PAGES.indexOf(new URLSearchParams(location.search).get("page"));   // dev snapshots: ?page=folders
  if (wanted >= 0) page = wanted;
  render();
  // The time left changes between events.
  setInterval(() => { if (PAGES[page] === "ready") renderProgress(); }, 1000);
  if (info.auto) setTimeout(clickThrough, 500);
}

start();
