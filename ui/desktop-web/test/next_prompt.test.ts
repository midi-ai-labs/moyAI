import assert from "node:assert/strict";
import test from "node:test";
import { acceptNextPrompt, advanceNextPrompt, nextPromptText, takeNextPromptRequest } from "../src/next_prompt.ts";
import { renderComposer } from "../src/render.ts";
import { DEFAULT_DESKTOP_RENDER_LOCAL_PRESENTATION } from "../src/render_projection.ts";
import type { DesktopWebState } from "../src/types.ts";

function state(patch: Partial<DesktopWebState> & { sessionId?: string | null } = {}): DesktopWebState {
  const { sessionId = "s1", ...rest } = patch;
  return {
    project_rows: [], selected_project_index: -1, busy: false, run_status_key: "completed",
    composer_commit_generation: "1", composer_submit_mode: "new_request", next_prompt_enabled: true, draft_prompt: "",
    draft_target: { workspacePath: "C:/w", sessionId, ownerGeneration: "1" }, ...rest,
  } as unknown as DesktopWebState;
}

test("a completed turn asks once and shows the reply only in that untouched chat", () => {
  const running = state({ busy: true, run_status_key: "running", composer_submit_mode: "steer" });
  const next = advanceNextPrompt(null, running, state())!;
  assert.equal(takeNextPromptRequest(next, state({ composer_submit_mode: "blocked" })), null);
  assert.equal(takeNextPromptRequest(next, state()), "s1");
  assert.equal(takeNextPromptRequest(next, state()), null);
  next.text = "テストも実行して";
  assert.equal(nextPromptText(next, state()), "テストも実行して");
  for (const other of [
    state({ sessionId: "s2" }), state({ composer_commit_generation: "2" }),
    state({ composer_submit_mode: "steer" }), state({ next_prompt_enabled: false }),
  ]) assert.equal(nextPromptText(next, other), null);
});

test("no suggestion is requested for reopened, stopped, typed or disabled work", () => {
  const running = state({ busy: true, run_status_key: "running" });
  assert.equal(advanceNextPrompt(null, null, state()), null);
  assert.equal(advanceNextPrompt(null, state({ sessionId: "s2", run_status_key: "idle" }), state()), null);
  assert.equal(advanceNextPrompt(null, { ...running, draft_target: { ...running.draft_target, sessionId: "s2" } }, state()), null);
  assert.equal(advanceNextPrompt(null, running, state({ run_status_key: "cancelled" })), null);
  for (const current of [state({ draft_prompt: "書きかけ" }), state({ next_prompt_enabled: false })]) {
    const next = advanceNextPrompt(null, running, current)!;
    assert.equal(takeNextPromptRequest(next, current), null);
    assert.equal(takeNextPromptRequest(next, state()), null);
  }
});

test("Tab fills only an empty main box that shows a suggestion", () => {
  const press = (patch: Record<string, unknown> = {}, field: Record<string, unknown> = {}) => {
    const events: string[] = [];
    const target = {
      id: "prompt", value: "", placeholder: "続けて", hasAttribute: () => true,
      setSelectionRange() {}, dispatchEvent(event: Event) { events.push(event.type); }, ...field,
    };
    let prevented = false;
    const accepted = acceptNextPrompt({
      key: "Tab", shiftKey: false, ctrlKey: false, altKey: false, metaKey: false, target,
      preventDefault() { prevented = true; }, ...patch,
    } as unknown as KeyboardEvent);
    return { accepted, prevented, value: target.value, events };
  };
  assert.deepEqual(press(), { accepted: true, prevented: true, value: "続けて", events: ["input"] });
  for (const result of [
    press({ shiftKey: true }), press({ key: "Enter" }), press({}, { value: "a" }),
    press({}, { hasAttribute: () => false }), press({}, { id: "side-chat-prompt" }),
  ]) assert.deepEqual([result.accepted, result.prevented, result.events.length], [false, false, 0]);
});

test("the suggestion is escaped, stays out of the draft and explains Tab", () => {
  const html = renderComposer(state({
    image_input: "", attached_images: [], workspace_path: "C:/w", access_mode: "auto_review", model_label: "m", token_meter_label: "", run_target: {},
  } as unknown as Partial<DesktopWebState>), {
    ...DEFAULT_DESKTOP_RENDER_LOCAL_PRESENTATION, nextPrompt: '"><b>x</b>',
  });
  assert.doesNotMatch(html, /<b>x/);
  assert.match(html, /data-next-prompt/);
  assert.match(html, /next-prompt-hint"><kbd>Tab<\/kbd>/);
});
