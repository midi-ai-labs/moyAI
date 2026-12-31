import assert from "node:assert/strict";
import test from "node:test";

import { focusFailures, motionFailures, narrowFailures, staticFailures } from "../scenarios/visual_layout_contract.mjs";

const motion = (overrides = {}) => ({ motion: { selected_running: "moyai-task-activity-running", background_running: "none",
  finalizing: "moyai-task-activity-finalizing", attention_iterations: "infinite", button_transition_s: 0.12, ...overrides } });

test("motion runs on the selected row only and stops when the user reduces motion", () => {
  const reduced = motion({ selected_running: "none", finalizing: "none", attention_iterations: "1", button_transition_s: 0.00001 });
  assert.deepEqual(motionFailures(motion(), reduced), []);
  assert.deepEqual(motionFailures(motion({ background_running: "moyai-task-activity-running" }), reduced), ["background-row-indicator-moves"]);
  assert.deepEqual(motionFailures(motion(), motion({ finalizing: "none", attention_iterations: "1", button_transition_s: 0 })), ["reduced-motion-still-animates"]);
  assert.deepEqual(motionFailures(motion(), { motion: { ...reduced.motion, button_transition_s: 0.2 } }), ["reduced-motion-transition"]);
});

const sample = {
  shapes: ["999px|solid|none", "5px|double|none", "2px|solid|matrix(0.7, 0.7, -0.7, 0.7, 0, 0)"],
  hidden_notice_display: "none",
  wraps: { list_name_fits: true, list_name_lines: 4, detail_name_fits: true, detail_name_lines: 4, compact_name_lines: 1,
    compact_name_overflow: "ellipsis", execution_text_fits: true, execution_pre_scrolls: true, agent_actions_inside: true },
  send: { wide_fits: true, wide_wider_than_icon: true },
};

test("states keep distinct shapes and long text stays inside its box", () => {
  assert.deepEqual(staticFailures(sample), []);
  assert.deepEqual(staticFailures({ ...sample, shapes: ["a", "a", "b"] }), ["task-states-share-a-shape"]);
  assert.deepEqual(staticFailures({ ...sample, wraps: { ...sample.wraps, list_name_fits: false } }), ["list-name-not-wrapped"]);
  assert.deepEqual(staticFailures({ ...sample, wraps: { ...sample.wraps, compact_name_lines: 3 } }), ["compact-name-not-one-line"]);
  assert.deepEqual(staticFailures({ ...sample, hidden_notice_display: "flex" }), ["hidden-notice-visible"]);
});

test("the output toggle is always reachable and the composer stays left of the drawer", () => {
  const wide = { toggle_display: "flex" }, narrow = { toggle_display: "grid" };
  const opened = { collapsed: false, pane: { left: 740 }, composer: { right: 700 } };
  assert.deepEqual(narrowFailures(wide, narrow, opened), []);
  assert.deepEqual(narrowFailures({ toggle_display: "none" }, narrow, opened), ["output-toggle-hidden-when-wide"]);
  assert.deepEqual(narrowFailures(wide, narrow, { ...opened, composer: { right: 800 } }), ["composer-under-drawer"]);
  assert.deepEqual(narrowFailures(wide, narrow, { ...opened, collapsed: true }), ["drawer-not-open"]);
});

test("the conversation focus ring is visible and drawn inside its box", () => {
  assert.deepEqual(focusFailures({ present: true, style: "solid", width: 2, offset: -2 }), []);
  assert.deepEqual(focusFailures({ present: true, style: "solid", width: 2, offset: 0 }), ["thread-focus-clipped"]);
  assert.deepEqual(focusFailures({ present: true, style: "none", width: 0, offset: 0 }), ["thread-focus-invisible"]);
});