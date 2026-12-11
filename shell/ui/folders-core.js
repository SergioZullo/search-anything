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

/// How a chosen folder stands: `probe` is the shell's own look (`folders_access`: readable, refused, missing, unreadable),
/// `summary` what an engine said of it (`missing`, `unreadable`). The shell's look is later than the engines', so when
/// there is one it decides; else an engine's word does.
function accessOf(summary, probe) {
  if (probe && probe.state) return probe.state;
  if (summary?.missing) return "missing";
  if (summary?.unreadable) return "refused";   // an engine can't tell why; permission is what it is, nearly always
  return "readable";
}

const REFUSED_TEXT = "Search Anything isn't allowed to read this folder";

/// The reasons the crawl left files out (never queued), in the engines' words, and what each says to a person.
const LEFT_OUT_REASONS = {
  "other type": "of types Search Anything doesn't read",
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
  module.exports = { HINT_NO_FOLDER, REFUSED_TEXT, LEFT_OUT_REASONS, foldersStep, foldersToLookAt, accessOf, folderReason,
    leftOutTotals, leftOutLabel, reasonLines };
}
