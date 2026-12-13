// The divider between the results and the preview in the window (window.js): how wide the preview may be, where a drag
// or a key puts it, and what is kept. No page needed, so ui-tests can run it. The width is in CSS pixels.
"use strict";

const SPLIT = {
  min: 340,           // the preview is never narrower: the toolbar (with "Open in <app>") and the facts need this much
  minContent: 320,    // the results keep at least this much
  maxShare: 0.7,      // and the preview never takes more than this part of the window
  defaultShare: 0.42, // before the person has chosen: this part of the window ...
  defaultFloor: 380,  // ... but not less than this
  defaultCeiling: 620, // ... and not more than this (a very wide window doesn't need a very wide preview)
  step: 16,           // an arrow key
  bigStep: 64,        // an arrow key with Shift
  kept: [200, 4000],  // what a kept width may be: anything else is ignored as damaged
};

/// The widest the preview may be in a split `total` wide. Never under `min`, whatever the window.
function maxWidth(total) {
  return Math.max(SPLIT.min, Math.min(Math.floor(total * SPLIT.maxShare), total - SPLIT.minContent));
}

function clampWidth(width, total) {
  if (!Number.isFinite(width)) return defaultWidth(total);
  return Math.round(Math.max(SPLIT.min, Math.min(maxWidth(total), width)));
}

/// What the preview measures before the person has chosen.
function defaultWidth(total) {
  const wanted = Math.max(SPLIT.defaultFloor, Math.min(SPLIT.defaultCeiling, Math.round(total * SPLIT.defaultShare)));
  return Math.round(Math.max(SPLIT.min, Math.min(maxWidth(total), wanted)));
}

/// The width to show: the kept one (null: none kept) fitted to this window.
function widthFor(kept, total) {
  return kept == null ? defaultWidth(total) : clampWidth(kept, total);
}

/// A drag: the pointer is at `pointerX`, and the preview's right edge is at `rightEdge` (both in the page's x).
function widthFromPointer(pointerX, rightEdge, total) {
  return clampWidth(rightEdge - pointerX, total);
}

/// A key on the divider: the new width, or null when the key is not the divider's. The preview is on the right, so
/// ← moves the divider left and grows it; Home is the narrowest and End the widest; Enter resets (null width means "back
/// to the default": the caller clears what was kept).
function widthFromKey(width, key, shift, total) {
  const step = shift ? SPLIT.bigStep : SPLIT.step;
  switch (key) {
    case "ArrowLeft": return { width: clampWidth(width + step, total) };
    case "ArrowRight": return { width: clampWidth(width - step, total) };
    case "Home": return { width: SPLIT.min };
    case "End": return { width: maxWidth(total) };
    case "Enter": return { width: defaultWidth(total), reset: true };
    default: return null;
  }
}

/// A width read back from the settings: a finite number in range, else null (the default).
function keptWidth(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return value >= SPLIT.kept[0] && value <= SPLIT.kept[1] ? Math.round(value) : null;
}

/// The buttons of the preview's toolbar, in focus order: what each is called to a screen reader (`label`), its tooltip,
/// and whether it shows words or only an icon. The shortcuts are the window's (window.js keydown).
function toolbarSpec(fileManager, mod) {
  return [
    { id: "open", label: "Open", title: "Open (↩)", text: "Open", primary: true },
    { id: "with", label: "Open With", title: "Open With…", text: "Open With ▾", menu: true },
    { id: "reveal", label: `Show in ${fileManager}`, title: `Show in ${fileManager} (${mod}↩)`, icon: "reveal" },
    { id: "copy", label: "Copy Path", title: "Copy Path", icon: "copy" },
  ];
}

if (typeof module !== "undefined") {
  module.exports = { SPLIT, maxWidth, clampWidth, defaultWidth, widthFor, widthFromPointer, widthFromKey, keptWidth, toolbarSpec };
}
