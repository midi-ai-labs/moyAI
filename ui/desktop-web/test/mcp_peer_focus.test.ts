import assert from "node:assert/strict";
import test from "node:test";
import { actionById, dispatchAction } from "../src/actions.ts";
import { renderMcpHistoryOverlay } from "../src/mcp_history_render.ts";
import { invalidateMcpHistory, mcpHistoryPresentation, type McpHistoryUiState } from "../src/mcp_history_state.ts";
import { historyRow, withHistory } from "./mcp_history_fixture.ts";

const payload = { index: -1, value: "" };
const render = (state: McpHistoryUiState) => renderMcpHistoryOverlay(mcpHistoryPresentation(state), true);

function selectTask(local: McpHistoryUiState) {
  const row = historyRow();
  local.rows = [row];
  local.selectedId = row.id;
  return row;
}

test("the current dialog offers history in both directions without the retired peer editor", async () => {
  await withHistory(async (_name, args) => ({ rows: [], anchor: null, next_offset: null, direction: args.direction }),
    async ({ context, local, calls }) => {
      for (const value of ["execution", "instruction"]) {
        await dispatchAction("mcp-history-direction", context, { ...payload, value });
        const html = render(local);
        const selected = [...html.matchAll(/<button[^>]*data-action="mcp-history-direction"[^>]*aria-pressed="true"[^>]*>/g)];
        assert.equal(selected.length, 1);
        assert.ok(selected[0][0].includes('data-value="' + value + '"'));
        assert.doesNotMatch(selected[0][0], /\bdisabled\b/);
        assert.doesNotMatch(html, /mcp-peer-|data-mcp-peer-field|type="password"/);
        assert.equal(context.uiState.settingsActionFocusContinuation, null);
      }
      assert.deepEqual(calls.map(call => call.name), ["mcp_history_list", "mcp_history_list"]);
    });
});

test("history controls match the enabled commands while the selected operation is pending and after failure", async () => {
  for (const kind of ["stop", "export"] as const) {
    let reject!: (error: Error) => void;
    const response = new Promise<never>((_resolve, fail) => { reject = fail; });
    await withHistory(async () => response, async ({ context, local, calls }) => {
      selectTask(local);
      function enabled(name: string) {
        const html = render(local);
        const button = [...html.matchAll(/<button\b[^>]*>/g)].find(([tag]) => tag.includes('data-action="' + name + '"'))?.[0];
        assert.ok(button);
        const available = !/\bdisabled\b/.test(button);
        assert.equal(actionById(name)?.enabled(context.getRenderModel()!, payload), available);
        return available;
      }
      const pending = dispatchAction("mcp-history-" + kind, context, payload);
      assert.equal(enabled("mcp-history-stop"), false);
      assert.equal(enabled("mcp-history-export"), false);
      assert.equal(enabled("mcp-history-refresh"), kind === "export");
      await dispatchAction("mcp-history-" + kind, context, payload);
      assert.equal(calls.length, 1);
      reject(new Error("connection lost"));
      await pending;
      assert.ok(local.detailError);
      assert.ok(render(local).includes(local.detailError));
      assert.ok(enabled("mcp-history-stop") && enabled("mcp-history-export") && enabled("mcp-history-refresh"));
      assert.equal(context.uiState.settingsActionFocusContinuation, null);
    });
  }
});

test("a late receipt for a different history direction or task cannot change the selected task", async () => {
  for (const mismatch of [{ direction: "execution" as const }, { id: "other" }]) {
    await withHistory(async () => ({ row: historyRow({ ...mismatch, can_stop: false }), markdown: "wrong task", truncated: false }),
      async ({ context, local }) => {
        const row = selectTask(local);
        await dispatchAction("mcp-history-stop", context, payload);
        assert.equal(local.rows[0], row);
        assert.equal(local.detail, null);
        assert.equal(local.notice, "");
        assert.doesNotMatch(render(local), /wrong task/);
      });
  }
});

test("a late operation cannot take focus or add messages after leaving and reopening history", async () => {
  for (const kind of ["stop", "export"] as const) {
    let resolve!: (value: unknown) => void;
    const response = new Promise(done => { resolve = done; });
    await withHistory(async () => response, async ({ context, local, view }) => {
      const row = selectTask(local);
      const pending = dispatchAction("mcp-history-" + kind, context, payload);
      view.overlay = "none";
      invalidateMcpHistory(local);
      view.overlay = "mcp_history";
      resolve(kind === "stop" ? { row: { ...row, can_stop: false }, markdown: "stale", truncated: false }
        : { path: "C:/stale.md" });
      await pending;
      assert.equal(local.rows[0], row);
      assert.equal(local.detail, null);
      assert.equal(local.notice, "");
      assert.doesNotMatch(render(local), /stale/);
      assert.equal(context.uiState.settingsActionFocusContinuation, null);
    });
  }
});
