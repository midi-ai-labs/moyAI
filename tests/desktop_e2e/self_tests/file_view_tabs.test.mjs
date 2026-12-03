import assert from "node:assert/strict";
import test from "node:test";

import { changesViewReady, contentViewReady, fileViewCall, FILE_VIEW_DESIGN, FILE_VIEW_RESPONSE } from "../scenarios/file_view_tabs.mjs";

const changes = {
  pane_visible: true, path: "design.md", mode: "changes",
  tabs: [{ action: "show-output-pane", selected: false }, { action: "select-file-tab", value: "design.md", selected: true }],
  diff: { removed: ["  PENDING -->"], added: ["  PENDING --> DONE"], numbered: true,
    removed_color: "rgba(120, 30, 30, 0.4)", added_color: "rgba(20, 110, 40, 0.4)" },
};

test("changes view needs the exact patch lines in red and green for the selected file", () => {
  assert.equal(changesViewReady(changes), true);
  assert.equal(changesViewReady({ ...changes, diff: { ...changes.diff, removed_color: "rgba(20, 110, 40, 0.4)" } }), false);
  assert.equal(changesViewReady({ ...changes, diff: { ...changes.diff, added: [] } }), false);
  assert.equal(changesViewReady({ ...changes, mode: "content" }), false);
  assert.equal(changesViewReady({ ...changes, tabs: [{ action: "select-file-tab", value: "design.md", selected: false }] }), false);
});

test("content view needs both diagrams rendered and tracks the reloaded line", () => {
  const content = { pane_visible: true, path: "design.md", mode: "content", content_diagrams: { ready: 2, error: 0 }, content_text: "# Design" };
  assert.equal(contentViewReady(content), true);
  assert.equal(contentViewReady({ ...content, content_diagrams: { ready: 1, error: 1 } }), false);
  assert.equal(contentViewReady(content, { reloaded: true }), false);
  assert.equal(contentViewReady({ ...content, content_text: "# Design\nRELOADED_BY_E2E" }, { reloaded: true }), true);
});

test("the scripted patch fixes the one broken line of the seeded design", () => {
  const call = fileViewCall();
  assert.equal(call.name, "apply_patch");
  assert.match(FILE_VIEW_DESIGN, /^ {2}PENDING -->$/m);
  assert.match(call.arguments.patch_text, /^- {2}PENDING -->$/m);
  assert.match(call.arguments.patch_text, /^\+ {2}PENDING --> DONE$/m);
  assert.match(FILE_VIEW_RESPONSE, /\[design\.md\]\(design\.md\)/);
  assert.match(FILE_VIEW_RESPONSE, /\[missing\.md\]\(missing\.md\)/);
  assert.ok(Buffer.byteLength(JSON.stringify(call.arguments), "utf8") <= 32768);
});
