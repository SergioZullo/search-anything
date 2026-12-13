// The logic of the folder lists (setup's folders step and Settings' Folders tab) with no page in it, so node can test it
// (shell/ui-tests/folders-core.test.js): when a folder may be looked at, what the button that goes on says, and how a folder
// that can't be read is told from one that has nothing to index. Nothing here touches the page or the shell. Names here must
// not collide with setup.js, settings.js or filters-core.js: they share one global scope in the page.
"use strict";

/// What setup's folders step shows and allows: nothing is searched until a folder is checked or added, so the button that goes
/// on waits for one. `searched` is how many folders the choice comes to.
function foldersStep({ firstTime, searched, last }) {
  if (!firstTime) return { label: "Save", disabled: !searched, hint: searched ? "" : HINT_NO_FOLDER };
  return { label: last ? "Done" : searched ? "Start indexing" : "Continue", disabled: !searched, hint: searched ? "" : HINT_NO_FOLDER };
}
const HINT_NO_FOLDER = "Nothing is searched until you check a folder or add one";

/// The listed folders that may be looked at now: checked (or with a checked subfolder), and not looked at yet. A folder
/// nobody has checked is never opened, not even to count what's in it: macOS asks the person for a protected one the
/// first time anything reads it, and it must ask only for what was chosen, when it was chosen.
function foldersToLookAt(rows, isSearched, looked) {
  return rows.filter((row) => isSearched(row) && !looked(row));
}

// MARK: Code folders at first setup (setup.js: "Add Code Folders…", and the "Search your code too?" step)

/// What a picker's folders do to a list (`list`: {rows, open, selection}): a subfolder of a folder listed opens there,
/// checked; any other folder is listed, checked (one already listed is just checked). `paths` are setup.js's spellings
/// of a path: {canon, same, inside, parentOf, key}.
function addPickedFolders(list, picked, paths) {
  for (const raw of picked) {
    const path = paths.canon(raw);
    const listed = list.rows.find((row) => paths.inside(path, row) && paths.same(paths.parentOf(path), row));
    if (listed) list.open.add(paths.key(listed));
    else if (!list.rows.some((row) => paths.same(row, path))) list.rows.push(path);
    list.selection.setSubfolder(path, true);
  }
}

/// The folders the "Search your code too?" step still has to offer: those found in the ordinary folders, less the ones
/// already added as code folders (the same folder, or inside one). Empty: the step is skipped.
function remainingCodeOffers(offered, codeFolders, paths) {
  return offered.filter((folder) => !codeFolders.some((code) => paths.same(folder, code) || paths.inside(folder, code)));
}

/// What leaving the folders step (or Save) applies, in order: the ordinary folders first, then the code folders. Code
/// folders only when there are some, or some were saved before: `set_code_folders` with none turns code search off.
function folderCommands({ folders, skipped, codeFolders, codeSkipped, codeSaved }) {
  const commands = [{ command: "apply_setup_folders", args: { folders, skipped } }];
  // An emptied list is sent too when this window saved code folders before (Back, then unchecking them): it turns code off.
  if (codeFolders.length || codeSaved) commands.push({ command: "set_code_folders", args: { folders: codeFolders, skipped: codeSkipped } });
  return commands;
}

/// Runs the commands one after the other and stops at the first that fails (the caller shows its error and may try
/// again: every command sets a whole list, so running them again is harmless).
async function runCommands(invoke, commands) {
  for (const { command, args } of commands) await invoke(command, args);
}

/// The code folders the "Search your code too?" step saves: the ones added on the folders step, and the ones checked in
/// the step (it saves a whole list, so it must keep the first ones).
function codeStepFolders(addedFolders, checked, paths) {
  return [...addedFolders, ...checked].filter((folder, index, all) => all.findIndex((other) => paths.same(other, folder)) === index);
}

/// How a chosen folder stands: `probe` is the shell's own look (`folders_access`: readable, refused, missing, unreadable),
/// `summary` what an engine said of it (`missing`, `unreadable`). The shell's look is later than the engines', so when
/// there is one it decides; else an engine's word does.
function accessOf(summary, probe) {
  if (probe && probe.state) return probe.state;
  if (summary?.missing) return "missing";
  if (summary?.unreadable) return "refused";   // an engine can't tell why; permission is what it is, nearly always
  return "readable";
}

const REFUSED_TEXT = "RayDex isn't allowed to read this folder";

/// The reasons the crawl left files out (never queued), in the engines' words, and what each says to a person.
const LEFT_OUT_REASONS = {
  "other type": "of types RayDex doesn't read",
  "app or bundle": "inside apps or bundles",
  "Photos library": "in a Photos library",
  "link or special file": "links or special files",
  "in the cloud, not downloaded": "only in the cloud, not downloaded",
  "inside a code project": "inside code projects, where only screenshots count",
  "dataset": "in folders that look like datasets",
  "code or data file": "code or data files",
  "excluded type": "of the file types you skip",
};

/// A reason that counts folders, not files: the Swift engine says "folders node_modules", the Rust one "folder: node_modules".
function folderReason(reason) {
  if (reason.startsWith("folders ")) return reason.slice("folders ".length);
  if (reason.startsWith("folder: ")) return reason.slice("folder: ".length);
  return null;
}

/// What the last sync left out of a folder: files the filters never queued (by type, place or rule). It is not a fault and
/// not a count of files that failed; those are "couldn't be read". Folders not opened are counted apart.
function leftOutTotals(leftOut) {
  let files = 0, folders = 0;
  for (const [reason, count] of Object.entries(leftOut || {})) {
    if (folderReason(reason) != null) folders += count; else files += count;
  }
  return { files, folders };
}

/// "301 left out" (never "not read": nothing went wrong), or null when nothing was.
function leftOutLabel(leftOut) {
  const { files } = leftOutTotals(leftOut);
  return files ? `${files.toLocaleString()} left out` : null;
}

/// One line per reason: what the crawl never queued from the folder, then what was skipped once read.
function reasonLines(leftOut, skippedReasons) {
  const byCount = (a, b) => b[1] - a[1];
  const left = Object.entries(leftOut || {}).sort(byCount).map(([reason, count]) => {
    const folder = folderReason(reason);
    return folder != null ? `${count.toLocaleString()} folders weren't opened (${folder})`
      : `${count.toLocaleString()} ${LEFT_OUT_REASONS[reason] || reason}`;
  });
  const skipped = Object.entries(skippedReasons || {}).sort(byCount).map(([reason, count]) => `${count.toLocaleString()} skipped: ${reason}`);
  return left.concat(skipped);
}

if (typeof module !== "undefined") {
  module.exports = { addPickedFolders, remainingCodeOffers, folderCommands, runCommands, codeStepFolders, HINT_NO_FOLDER, REFUSED_TEXT, LEFT_OUT_REASONS, foldersStep, foldersToLookAt, accessOf, folderReason,
    leftOutTotals, leftOutLabel, reasonLines };
}
