import assert from "node:assert/strict";
import test from "node:test";
import { renderMemory } from "../src/project_memory.ts";
import { dispatchAction } from "../src/actions.ts";
import { actionContext } from "./action_context_fixture.ts";
import { desktopState } from "./desktop_state_fixture.ts";

test("a project memory button targets the clicked project while retaining the current chat owner", async () => {
  const current = desktopState({ project_rows: [
    { project_id: "open", label: "同名", path: "C:/workspace" },
    { project_id: "target", label: "同名", path: "C:/another" },
  ] }, "session-a");
  const view = actionContext(current);
  const previousDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  let mounted = false;
  const sent: unknown[] = [];
  const modal = { innerHTML: "", addEventListener() {}, setAttribute() {}, showModal() { mounted = true; } };
  Object.defineProperty(globalThis, "document", { configurable: true, value: {
    querySelector: () => mounted ? modal : null, createElement: () => modal, body: { appendChild() {} },
  } });
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: {
    invoke: async (name: string, args: unknown) => {
      sent.push({ name, args });
      return { enabled: true, revision: "revision-a", notes: [] };
    },
  } } });
  try {
    const open = () => dispatchAction("project-memory", view, { index: 1, value: "" });
    current.hub_project_open = true;
    await open();
    current.hub_project_open = false;
    current.navigation_admission_open = false;
    await open();
    assert.equal(sent.length, 0);
    current.navigation_admission_open = true;
    await open();
    await open();
    assert.equal(mounted, true);
    assert.match(modal.innerHTML, /同名/);
    assert.deepEqual(sent, [{ name: "project_memory", args: {
      index: 1, expectedTarget: { workspacePath: current.workspace_path, ownerProjectId: "open", ownerSessionId: "session-a", rowId: "target" },
      request: { op: "view" },
    } }]);
  } finally {
    if (previousDocument) Object.defineProperty(globalThis, "document", previousDocument);
    else delete (globalThis as Record<string, unknown>).document;
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else delete (globalThis as Record<string, unknown>).window;
  }
});

test("memory settings reflect the saved choice and explain the history that remains", () => {
  const disabled = { enabled: false, revision: null, notes: [] };
  const firstUse = renderMemory({ ...disabled, enabled: true, revision: "initial" }, null);
  assert.match(firstUse, /role="switch" aria-checked="true"/);
  assert.match(firstUse, /利用料/);
  const html = renderMemory(disabled, null);
  assert.match(html, /role="switch" aria-checked="false"/);
  assert.match(html, /10分/);
  assert.match(html, /履歴に残ります/);
  assert.doesNotMatch(renderMemory(disabled, "project"), /data-memory="edit"/);
});

test("project memories display user and assistant sources as plain text", () => {
  const html = renderMemory({
    enabled: true, revision: "r",
    notes: [{
      id: "a", revision: "v", title: "A & B", detail: "<img src=x>", edited: true,
      sources: [{ number: 7, author: "user", at_ms: 1 }, { number: 13, author: "assistant", at_ms: 2 }],
    }],
  }, "local");
  assert.match(html, /本人の発言 #7/);
  assert.match(html, /AIの発言 #13/);
  assert.match(html, /本人が編集済み/);
  assert.match(html, /A &amp; B/);
  assert.doesNotMatch(html, /<img/);
  assert.match(html, /data-memory="delete"/);
});

test("latest organization distinguishes no history, no changes, saved notes and a safe explanation", () => {
  const state = { enabled: true, revision: "r", notes: [] };
  const at_ms = new Date(2026, 11, 27, 12, 34).getTime();
  assert.match(renderMemory(state, "local"), /まだ整理の記録はありません/);
  const saved = renderMemory({ ...state, last: { at_ms, outcome: { kind: "saved", count: 2 } } }, "local");
  assert.match(saved, /前回の整理.*12:34.*2件を保存/);
  assert.match(renderMemory({ ...state, last: { at_ms, outcome: { kind: "empty" } } }, "local"), /新たに残す内容はありません/);
  const last = { at_ms, outcome: { kind: "failed", reason: "network", raw: "private content" } } as const;
  const failed = renderMemory({ ...state, last }, "local");
  assert.match(failed, /失敗（AIとの通信/);
  assert.doesNotMatch(failed, /private content/);
  assert.doesNotMatch(renderMemory({ ...state, enabled: false, last }, "local"), /前回の整理/);
});

