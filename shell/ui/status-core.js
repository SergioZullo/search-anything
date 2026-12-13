// What the shell's status snapshot (status.rs) says, as the pages' words, with no page in it so node can test it
// (shell/ui-tests/status-core.test.js). The shell already words `line`, `caveat` and `badge`; what lives here is what a
// page adds to them. Names here must not collide with setup.js, settings.js or folders-core.js: they share one scope.
"use strict";

/// Setup's last step while the files are read and what is added to them goes on ("adding": meaning, code structure,
/// descriptions). The shell's own line says which and how far; the bar follows `progress`.
function addingView(state) {
  const fraction = typeof state.progress === "number" ? Math.max(0, Math.min(0.99, state.progress)) : null;
  return {
    label: state.line || "Adding to your files",
    fraction,
    time: fraction == null ? "" : `${Math.floor(fraction * 100)}%`,
    note: "Everything read is searchable now; this makes the results better as it goes.",
  };
}

/// Settings' counts under the status line: "1,200 of 1,205 files searchable · 5 waiting · 3 tried again at the next check".
function statusDetail(state) {
  const n = (value) => (value || 0).toLocaleString();
  const parts = [`${n(state.searchable)} of ${n(state.files)} files searchable`];
  if (state.pending) parts.push(`${n(state.pending)} waiting`);
  const parked = Math.min(state.parked || 0, state.pending || 0);
  if (parked) parts.push(`${n(parked)} tried again at the next check`);
  if (state.unfinished) parts.push(`${n(state.unfinished)} long ${state.unfinished === 1 ? "file" : "files"} to finish`);
  return parts.join(" · ");
}

if (typeof module !== "undefined") module.exports = { addingView, statusDetail };
