import assert from "node:assert/strict";
import test from "node:test";
import { renderMemory } from "../src/project_memory.ts";

test("memory is opt-in and explains the history that remains", () => {
  const disabled = { enabled: false, revision: null, notes: [] };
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
  const last = { at_ms, outcome: { kind: "failed", reason: "network", raw: "private content" } };
  const failed = renderMemory({ ...state, last }, "local");
  assert.match(failed, /失敗（AIとの通信/);
  assert.doesNotMatch(failed, /private content/);
  assert.doesNotMatch(renderMemory({ ...state, enabled: false, last }, "local"), /前回の整理/);
});

