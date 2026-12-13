// The words and the decisions behind Settings → Models, with no page in them, so node can test them
// (shell/ui-tests/models-core.test.js). Nothing here touches the page or the shell. Names here must not collide with
// settings.js or the other page scripts: they share one global scope in the page.
"use strict";

/// The state of one download as a line under its switch, and what the page may offer next. `item` is one of the shell's
/// `models_info` items: {id, title, size, total, on, present, state, bytes, why, problem}.
function modelStatus(item) {
  const percent = item.total ? Math.min(99, Math.floor((100 * (item.bytes || 0)) / item.total)) : 0;
  switch (item.state) {
    case "downloading":
      return { text: `Downloading… ${percent}%${item.problem ? ` (${item.problem}; trying again)` : ""}`, retry: false, tone: "busy" };
    case "queued":
      return { text: "Waiting for the other download to finish…", retry: false, tone: "busy" };
    case "checking":
      return { text: "Checking the download…", retry: false, tone: "busy" };
    case "failed":
      return { text: `Couldn't be downloaded: ${item.why || "try again"}`, retry: true, tone: "problem" };
    case "ready":
      return { text: item.on ? "Ready" : `Downloaded, switched off. Using ${item.size} of disk space.`, retry: false, tone: "" };
    default:
      // Not here. On means a download that stopped before it was whole; off means nothing was asked.
      return item.on
        ? { text: "Not downloaded yet.", retry: true, tone: "problem" }
        : { text: `Not downloaded. Switching it on downloads ${item.size}.`, retry: false, tone: "" };
  }
}

/// What the switch's note says it brings along: switching a model on also switches on what it needs, and the person is told
/// what and how big, because that is a download too.
function alsoTurnsOn(item, items) {
  if (!item.needsId) return "";
  const needed = items.find((other) => other.id === item.needsId);
  return needed && !needed.on ? `Also turns on “${needed.title}” (${needed.size}).` : "";
}

/// What switching `item` off does to the others: they stop with it.
function alsoTurnsOff(item, items) {
  return items.filter((other) => other.needsId === item.id && other.on).map((other) => other.title);
}

/// The question put before a file is deleted: what it frees, and what it takes away.
function deleteQuestion(item) {
  return `Delete “${item.title}”? This frees ${item.size}. Switching it on again downloads it again.`;
}

/// The note about what isn't indexed without a model, from the shell's `left` list, or "" when nothing is left out.
function leftOutNote(left) {
  return (left || []).map((one) => one.note).join(" ");
}

/// The line above the list, in plain words, for where the choices leave search.
function modelsSummary(info) {
  const on = (id) => (info.items || []).some((item) => item.id === id && item.on);
  if (!on("text")) return "Nothing is downloaded for searching: files are found by the words in them.";
  if (!on("media")) return "Files are found by what they mean. Pictures, sound and video aren't read.";
  return "Files, photos and scanned pages are found by what they mean.";
}

if (typeof module !== "undefined") {
  module.exports = { modelStatus, alsoTurnsOn, alsoTurnsOff, deleteQuestion, leftOutNote, modelsSummary };
}
