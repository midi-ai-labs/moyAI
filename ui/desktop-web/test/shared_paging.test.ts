import assert from "node:assert/strict";
import test from "node:test";
import { renderSharedWork } from "../src/shared_work_render.ts";
import { dispatchShared, sharedContext, sharedProjection, sharedUiFixture } from "./shared_work_fixture.ts";
import requests from "./shared_paging_requests.json" with { type: "json" };

function conversation() {
  const p = sharedProjection({ selected_conversation_id: "conversation-a", selected_job_id: "job-a",
    detail: { id: "job-a", project_id: "project-a", root_id: "job-a", parent_id: null,
      conversation_id: "conversation-a", environment_id: "env-a", title: "最新の仕事", input: {}, result: null,
      state: "running", awaiting_child_id: null, revision: 3, created_at_ms: 3, updated_at_ms: 4 },
    inbox: { items: [], next_before: "notice-2", unread_count: 0 },
    transcript: { items: [{ position: 1, kind: "message", payload: {} }], next_after: 1 },
  });
  const job = p.status!.jobs[0];
  job.conversation_id = "conversation-a";
  p.conversation_history = {
    project_id: "project-a", conversation_id: "conversation-a", snapshot: 4, next_before: 2,
    jobs: [job, { ...job, id: "older-job", state: "succeeded", can_cancel: false }]
      .map(job => ({ job, input: { prompt: job.id }, result: null, artifacts: [], more_artifacts: false })),
  };
  return p;
}

for (const action of Object.keys(requests) as (keyof typeof requests)[]) {
  test(`shared ${action} sends the Rust paging request for the displayed target`, async () => {
    const local = sharedUiFixture();
    const p = conversation();
    local.projection = p;
    const context = sharedContext(local);
    const html = renderSharedWork(local);
    const value = action === "detail" ? "older-job" : "";
    const control = `data-action="shared-${action}"` + (value ? ` data-value="${value}"` : "");
    assert.ok(html.includes(control), control);
    const sent: unknown[] = [];
    const original = Object.getOwnPropertyDescriptor(globalThis, "window");
    Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: {
      invoke: async (name: string, args: unknown) => {
        sent.push({ name, args });
        return { ...p, revision: "2" };
      },
    } } });
    try {
      local.conceal = true;
      await dispatchShared(context, action, value);
      local.conceal = false;
      if (action === "detail") {
        assert.equal(p.status!.jobs.some(row => row.id === value), false, "an old job need not be in the recent list");
        await dispatchShared(context, action, "missing");
      }
      if (action === "detail" || action === "history-next") {
        for (const wrong of [{ project_id: "other" }, { conversation_id: "other" }]) {
          local.projection = { ...p, conversation_history: { ...p.conversation_history!, ...wrong } };
          await dispatchShared(context, action, value);
        }
        local.projection = p;
      }
      assert.equal(sent.length, 0);
      const first = dispatchShared(context, action, value);
      await dispatchShared(context, action, value);
      await first;
      assert.deepEqual(sent, [{ name: "shared_work_command", args: {
        expectedGeneration: "1", request: requests[action],
      } }]);
      assert.equal(local.projection?.revision, "2");
      assert.equal(local.error, "");
    } finally {
      if (original) Object.defineProperty(globalThis, "window", original);
      else delete (globalThis as Record<string, unknown>).window;
    }
  });
}
