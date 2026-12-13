// The words under the "Describe documents" switch in Settings' Folders tab, with no page in it, so node can test them
// (shell/ui-tests/describe-core.test.js). The model is the one the method descriptions use, so its download is named
// only until it is here. Nothing here touches the page or the shell. Names here must not collide with settings.js or the
// other page scripts: they share one global scope in the page.
"use strict";

/// The note under the switch. `model` is the descriptions' model as the shell reports it (its `state`).
function describeNote(model) {
  const base = "A local model writes a sentence about each document, so you can find it by what it's about.";
  return model && model.state === "ready" ? base : `${base} Downloads 1.3 GB once.`;
}

if (typeof module !== "undefined") {
  module.exports = { describeNote };
}
