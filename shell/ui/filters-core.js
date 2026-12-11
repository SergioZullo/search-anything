// The logic of Settings' Filters tab and its Computer use controls, with no page in it, so node can test it
// (shell/ui-tests/filters-core.test.js). settings.js makes the calls and shows what comes back. Nothing here touches the
// page or the shell. Names here must not collide with settings.js or shortcut.js: they share one global scope in the page.
"use strict";

/// The usual code file types, offered as chips. Without dots: the shell keeps types as the crawl reads them (lowercase).
const USUAL_TYPES = ["cs", "cshtml", "razor", "ts", "tsx", "js", "jsx", "html", "css", "scss", "json", "xml", "yaml", "sql",
  "py", "go", "rs", "java", "kt", "swift", "php", "rb", "c", "h", "cpp", "sh", "ps1", "md"];

/// Titles and lines for the presets the page knows, by the name the shell gives (presets.rs). A preset not here shows with
/// its name made readable and the shell's reason as its line.
const PRESET_TEXT = {
  dependencies: { title: "Dependencies",
    line: "Other people's code that a package manager keeps: node_modules, venv, Pods, vendor and similar." },
  build_output: { title: "Build output",
    line: "What building leaves behind: build, dist, out, target, obj and coverage." },
  generated_code: { title: "Generated code",
    line: "Files a tool wrote from a description: *.Designer.cs, *.g.cs, *.pb.go, migration snapshots." },
  bundled_libraries: { title: "Bundled web libraries",
    line: "Copies of jQuery, Bootstrap and other web libraries kept in a project. Your own files stay." },
  editor_folders: { title: "Editor and tool folders",
    line: ".vs, .idea, .vscode, .git, .svn, .hg, .fleet and xcuserdata." },
  maybe_source: { title: "bin, packages and lib folders",
    line: "Build output in some repos and source in others. Off: these folders are searched." },
};

/// The most problem lines shown; the rest are counted.
const PROBLEM_LIMIT = 50;
/// The most reason rows in the preview's table, the last one being "and N more" when there are more reasons.
const TABLE_ROWS = 12;
/// The most file types one code folder list may name: each one is a chip on the page.
const TYPES_LIMIT = 200;
/// Memory slider: steps of this many MB from the minimum; the maximum is always the last stop.
const MEMORY_STEP = 50;
/// Ranges when the answer gives none (limits_get's `ranges` is what the shell allows).
const RANGE_FALLBACK = { memoryMb: [300, 2048], minBatteryPercent: [0, 95], threads: [1, 8] };

/// One type as the shell keeps it: no leading dots or stars, lowercase.
function normalizeType(type) {
  return String(type || "").trim().replace(/^[*.]+/, "").toLowerCase();
}

/// What the person typed for types: separated by commas or spaces, dots and stars dropped, duplicates and empties dropped.
function parseTypes(text) {
  const seen = new Set();
  for (const part of String(text || "").split(/[\s,;]+/)) {
    const type = normalizeType(part);
    if (type) seen.add(type);
  }
  return [...seen];
}

/// Two lists of types are the same set, in any order.
function sameTypes(a, b) {
  const left = [...new Set(a.map(normalizeType).filter(Boolean))].sort();
  const right = [...new Set(b.map(normalizeType).filter(Boolean))].sort();
  return left.length === right.length && left.every((type, index) => type === right[index]);
}

/// `"all"`, or `{ only: [types] }`, as the shell writes them.
function sameCodeTypes(a, b) {
  if (a === "all" || b === "all") return a === b;
  return sameTypes(a.only, b.only);
}

/// `"all"`, or `{ only: [normalized types] }`. Anything else is All.
function readCodeTypes(raw) {
  if (raw && typeof raw === "object" && Array.isArray(raw.only)) {
    return { only: [...new Set(raw.only.map(normalizeType).filter(Boolean))] };
  }
  return "all";
}

/// The shell's preset list (filters_get's `presets`: `{ name, on, default, reason, patterns }`) as a draft's booleans by name.
/// A draft's own object of booleans is accepted too, so that a draft can be normalized the same way.
function presetsOf(list) {
  const presets = {};
  if (list && typeof list === "object" && !Array.isArray(list)) {
    for (const [name, on] of Object.entries(list)) presets[name] = Boolean(on);
    return presets;
  }
  for (const preset of Array.isArray(list) ? list : []) {
    if (preset && typeof preset.name === "string") presets[preset.name] = Boolean(preset.on);
  }
  return presets;
}

/// The presets for the page, in the shell's order: a title and a line from the map (or readable from the name and the
/// shell's reason), and the first patterns.
function readPresetList(answer) {
  const list = Array.isArray((answer || {}).presets) ? answer.presets : [];
  return list.filter((preset) => preset && typeof preset.name === "string").map((preset) => {
    const known = PRESET_TEXT[preset.name];
    return {
      key: preset.name,
      title: known ? known.title : readableName(preset.name),
      line: known ? known.line : String(preset.reason || ""),
      on: Boolean(preset.on),
      patterns: (Array.isArray(preset.patterns) ? preset.patterns : []).map(String),
    };
  });
}

/// "vendored_assets" becomes "Vendored assets".
function readableName(name) {
  const words = name.replace(/_/g, " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/// The filters as the shell gives them, in the shape the page edits and sends: ignore text, presets by name, code types.
function readFilters(answer) {
  const source = answer || {};
  return {
    ignore: typeof source.ignore === "string" ? source.ignore : "",
    presets: presetsOf(source.presets),
    codeTypes: readCodeTypes(source.codeTypes),
  };
}

/// Whether a draft can be saved: All types, or at least one type chosen.
function typesReady(codeTypes) {
  return codeTypes === "all" || codeTypes.only.length > 0;
}

/// Whether a draft would save something different from what is saved. The order of the types does not count.
function sameFilters(draft, saved) {
  if (draft.ignore !== saved.ignore) return false;
  const keys = new Set([...Object.keys(draft.presets), ...Object.keys(saved.presets)]);
  for (const key of keys) {
    if (Boolean(draft.presets[key]) !== Boolean(saved.presets[key])) return false;
  }
  return sameCodeTypes(draft.codeTypes, saved.codeTypes);
}

function filtersChanged(draft, saved) {
  return !sameFilters(draft, saved);
}

/// "All" or "Only these" as the mode switches. Only these starts from the usual types.
function switchTypes(codeTypes, mode) {
  if (mode === "all") return "all";
  if (codeTypes === "all") return { only: [...USUAL_TYPES] };
  return codeTypes;
}

/// A chip switched on or off. Nothing happens in All.
function toggleType(codeTypes, type, on) {
  if (codeTypes === "all") return "all";
  const kept = codeTypes.only.filter((other) => normalizeType(other) !== normalizeType(type));
  return { only: on ? [...kept, normalizeType(type)] : kept };
}

/// Types typed into the field join the list, without repeats.
function addTypes(codeTypes, text) {
  if (codeTypes === "all") return "all";
  return { only: [...new Set([...codeTypes.only, ...parseTypes(text)])] };
}

/// The check's problems (filters_check: `{ line, text, kind, problem }`), each worded "Line n: problem". A too-many problem
/// is shown once. Past PROBLEM_LIMIT the rest are counted in `more`.
function problemLines(problems) {
  const valid = (Array.isArray(problems) ? problems : [])
    .filter((problem) => problem && Number.isFinite(Number(problem.line)) && typeof problem.problem === "string")
    .sort((a, b) => Number(a.line) - Number(b.line));
  const shown = [];
  let tooMany = false;
  for (const problem of valid) {
    if (problem.kind === "too_many") {
      if (tooMany) continue;
      tooMany = true;
    }
    shown.push({ line: Number(problem.line), text: `Line ${Number(problem.line)}: ${problem.problem}` });
  }
  return {
    lines: shown.slice(0, PROBLEM_LIMIT),
    more: Math.max(0, shown.length - PROBLEM_LIMIT),
  };
}

/// The count answer (filters_count) added up over its roots: the files kept and left out, the table by reason (largest
/// first; past TABLE_ROWS the last row is "and N more", with their files), the kept files by type for the chips, whether
/// the count stopped early (`atLeast`), and the folders that could not be looked in.
function countTotals(answer) {
  const source = answer || {};
  const roots = Array.isArray(source.roots) ? source.roots : [];
  let kept = 0;
  const byType = {};
  const reasons = {};
  for (const root of roots) {
    kept += Number(root.kept) || 0;
    for (const [type, count] of Object.entries(root.keptByType || {})) byType[type] = (byType[type] || 0) + count;
    for (const [reason, removed] of Object.entries(root.removed || {})) {
      reasons[reason] = (reasons[reason] || 0) + (Number(removed.files) || 0);
    }
  }
  const entries = Object.entries(reasons).filter(([, count]) => count > 0)
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  const shownEntries = entries.length > TABLE_ROWS ? entries.slice(0, TABLE_ROWS - 1) : entries;
  const rows = shownEntries.map(([reason, count]) => ({ reason, count }));
  if (entries.length > TABLE_ROWS) {
    const rest = entries.slice(TABLE_ROWS - 1);
    rows.push({ reason: `and ${rest.length} more`, count: rest.reduce((sum, [, count]) => sum + count, 0), more: rest.length });
  }
  return {
    noRoots: roots.length === 0,
    kept,
    leftOut: entries.reduce((sum, [, count]) => sum + count, 0),
    byType,
    rows,
    atLeast: source.atLeast === true,
    unavailable: (Array.isArray(source.unavailable) ? source.unavailable : []).map(String),
  };
}

/// "59,924 files would be scanned, 4,310 left out"; "at least" in front of both when the count stopped early.
function countSummary(kept, leftOut, atLeast) {
  const prefix = atLeast ? "at least " : "";
  const files = `${prefix}${kept.toLocaleString("en-US")} ${kept === 1 && !atLeast ? "file" : "files"}`;
  return `${files} would be scanned, ${prefix}${leftOut.toLocaleString("en-US")} left out`;
}

/// "Couldn't look in 2 folders".
function unavailableText(count) {
  return `Couldn't look in ${count} ${count === 1 ? "folder" : "folders"}`;
}

/// Answers that come late are dropped: `next()` starts a request and gives its number, `isCurrent` says whether it is
/// still the newest, `cancel()` makes every one in flight stale.
function sequencer() {
  let last = 0;
  return {
    next() { last += 1; return last; },
    isCurrent(id) { return id === last; },
    cancel() { last += 1; },
  };
}

/// The limits draft: the `limits` object exactly as the shell gave it. Its defaults, changes and ranges are not part of it.
function limitsOf(answer) {
  const limits = (answer || {}).limits;
  return limits && typeof limits === "object" ? { ...limits } : {};
}

/// A new limits object with one known field changed. The old one is not touched, and a field the limits do not have is
/// refused (the shell refuses unknown fields).
function setLimit(limits, key, value) {
  if (!Object.prototype.hasOwnProperty.call(limits, key)) return limits;
  return { ...limits, [key]: value };
}

function limitsChanged(a, b) {
  const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
  return [...keys].some((key) => JSON.stringify(a[key]) !== JSON.stringify(b[key]));
}

/// The texts of what the shell changed to fit, as it gave them.
function limitChanges(answer) {
  const changes = (answer || {}).changes;
  return Array.isArray(changes) ? changes.map(String) : [];
}

/// The ranges the page's controls take: the answer's, else the fallbacks.
function limitRanges(answer) {
  const given = (answer || {}).ranges || {};
  const pick = (key) => (Array.isArray(given[key]) && given[key].length === 2 ? given[key] : RANGE_FALLBACK[key]);
  return { memoryMb: pick("memoryMb"), minBatteryPercent: pick("minBatteryPercent"), threads: pick("threads") };
}

/// Memory slider stops: the number of steps from the minimum to the maximum; the last stop is the maximum even when it is
/// not on a step.
function memoryStops([min, max]) {
  return Math.ceil((max - min) / MEMORY_STEP);
}

/// The value at a slider stop, MB.
function memoryAt(index, [min, max]) {
  return Math.min(min + index * MEMORY_STEP, max);
}

/// The stop nearest a value, MB (a stored value that is not on a stop shows at the nearest one; nothing is written).
function memoryIndex(value, range) {
  const [min, max] = range;
  if (value >= max) return memoryStops(range);
  return Math.max(0, Math.min(memoryStops(range), Math.round((value - min) / MEMORY_STEP)));
}

/// A whole number typed into a field, or null when it is not one. Range checks are the shell's (it says what it used).
function wholeNumber(text) {
  const trimmed = String(text ?? "").trim();
  if (!/^-?\d+$/.test(trimmed)) return null;
  return Number(trimmed);
}

if (typeof module !== "undefined") {
  module.exports = { USUAL_TYPES, PRESET_TEXT, PROBLEM_LIMIT, TABLE_ROWS, TYPES_LIMIT, MEMORY_STEP, RANGE_FALLBACK,
    normalizeType, parseTypes, sameTypes, presetsOf, readPresetList, readCodeTypes, readFilters, typesReady, sameFilters,
    filtersChanged, switchTypes, toggleType, addTypes, problemLines, countTotals, countSummary, unavailableText, sequencer,
    limitsOf, setLimit, limitsChanged, limitChanges, limitRanges, memoryStops, memoryAt, memoryIndex, wholeNumber };
}
