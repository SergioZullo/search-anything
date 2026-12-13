// Run: node --test shell/ui-tests/
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const core = require("../ui/status-core.js");

// What status.rs sends while every file is read and meaning is 63% added.
const adding = { activity: "adding", line: "Words ready · adding meaning 63%", progress: 0.63, caveat: "Meaning isn't added to some files yet (63%)",
  badge: "Adding meaning", files: 2305, searchable: 2305, pending: 0, parked: 0, unfinished: 0 };
const parked = { activity: "idle", line: "2 files waiting · 2 tried again at the next check", progress: null, files: 10, searchable: 8, pending: 2, parked: 2, unfinished: 0 };

test("setup shows the stage's own line and a bar below full for activity adding", () => {
  const view = core.addingView(adding);
  assert.equal(view.label, "Words ready · adding meaning 63%");
  assert.equal(view.fraction, 0.63);
  assert.ok(![view.label, view.time, view.note].some((text) => text.includes("100%") || text.includes("Looking at your folders")));
});

test("a full progress is held under the end while the stage runs", () => {
  assert.equal(core.addingView({ ...adding, progress: 1 }).fraction, 0.99);
  assert.equal(core.addingView({ ...adding, progress: null }).time, "");
});

test("settings' counts say files set aside come back", () => {
  assert.equal(core.statusDetail(parked), "8 of 10 files searchable · 2 waiting · 2 tried again at the next check");
  assert.equal(core.statusDetail(adding), "2,305 of 2,305 files searchable");
});
