import assert from "node:assert/strict";
import test from "node:test";

import { NO_NEW_WORK, WAITING_LOCAL_TASK, preparationCancelled, waitingForRunningRequest } from "../scenarios/shell_update_preparation.mjs";

const waiting = {
  notice_visible: true, notice_title: "更新の準備中", preparation: { local_tasks: 1 },
  waits: [WAITING_LOCAL_TASK], notes: [NO_NEW_WORK], run_status_key: "running", busy: true,
  exit_requested: false, file_menu_open: false,
};

test("preparation must wait for the running request without stopping it", () => {
  assert.equal(waitingForRunningRequest(waiting), true);
  assert.equal(waitingForRunningRequest({ ...waiting, run_status_key: "cancelled" }), false);
  assert.equal(waitingForRunningRequest({ ...waiting, exit_requested: true }), false);
  assert.equal(waitingForRunningRequest({ ...waiting, waits: [] }), false);
  assert.equal(waitingForRunningRequest({ ...waiting, file_menu_open: true }), false);
});

test("cancel removes the notice and keeps the request running", () => {
  const cancelled = { ...waiting, notice_visible: false, preparation: null };
  assert.equal(preparationCancelled(cancelled), true);
  assert.equal(preparationCancelled({ ...cancelled, preparation: { local_tasks: 1 } }), false);
  assert.equal(preparationCancelled({ ...cancelled, run_status_key: "completed" }), false);
});
