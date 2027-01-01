import assert from "node:assert/strict";
import test from "node:test";
import { dispatchAction } from "../src/actions.ts";
import { actionContext, type MutationCall } from "./action_context_fixture.ts";
import { desktopState } from "./desktop_state_fixture.ts";

import {
  beginSessionSettingsMutation,
  clearSessionSettings,
  createSessionSettingsState,
  finishSessionSettingsMutation,
  reconcileSessionSettings,
  sameSessionSettingsTarget,
  sessionSettingsApplyEnabled,
  sessionSettingsMutationPending,
  updateSessionSettingsDraft,
  validateSessionSettingsDraft,
  type SessionSettingsDraft,
  type SessionSettingsTarget,
} from "../src/session_settings_state.ts";

const TARGET: SessionSettingsTarget = {
  workspacePath: "C:/workspace-a",
  rootSessionId: "root-a",
  settingsRevision: "9007199254740993",
  configGeneration: "9007199254740994",
  runtimeOwnerToken: "runtime-a",
};

const VALUES: SessionSettingsDraft = {
  baseUrl: "http://127.0.0.1:1234/v1",
  model: "qwen-local",
  providerProfile: "openai_compatible",
  apiKeyEnv: "",
  contextWindow: "32768",
  accessMode: "auto_review",
};

test("session draft owns baseline, dirty state, and typed local validation for one exact root", () => {
  const state = createSessionSettingsState();
  assert.equal(reconcileSessionSettings(state, TARGET, VALUES), false);
  assert.deepEqual(state.owner, TARGET);
  assert.deepEqual(state.baseline, VALUES);
  assert.deepEqual(state.draft, VALUES);
  assert.notEqual(state.baseline, VALUES);
  assert.notEqual(state.draft, VALUES);
  assert.equal(state.dirty, false);
  assert.equal(state.validation?.ok, true);
  assert.equal(sessionSettingsApplyEnabled(state), false);

  assert.equal(updateSessionSettingsDraft(state, TARGET, "model", "next-model"), true);
  assert.equal(state.dirty, true);
  assert.equal(state.validation?.ok, true);
  assert.equal(sessionSettingsApplyEnabled(state), true);

  assert.equal(updateSessionSettingsDraft(state, TARGET, "baseUrl", "file:///provider.sock"), true);
  assert.equal(state.validation?.invalidField, "baseUrl");
  assert.equal(sessionSettingsApplyEnabled(state), false);
  assert.equal(updateSessionSettingsDraft(state, TARGET, "baseUrl", VALUES.baseUrl), true);
  assert.equal(updateSessionSettingsDraft(state, TARGET, "model", VALUES.model), true);
  assert.equal(state.dirty, false);
  assert.equal(sessionSettingsApplyEnabled(state), false);
});

test("validation accepts an inherited local context budget, Rust integer bounds, and the three access modes", () => {
  assert.equal(validateSessionSettingsDraft({ ...VALUES, contextWindow: "" }).ok, true);
  assert.equal(validateSessionSettingsDraft({ ...VALUES, contextWindow: "0" }).invalidField, "contextWindow");
  assert.equal(
    validateSessionSettingsDraft({ ...VALUES, contextWindow: "4294967296" }).invalidField,
    "contextWindow",
  );
  assert.equal(validateSessionSettingsDraft({ ...VALUES, accessMode: "auto_review" }).ok, true);
  assert.equal(validateSessionSettingsDraft({ ...VALUES, accessMode: "full_access" }).ok, true);
  assert.equal(validateSessionSettingsDraft({
    ...VALUES,
    accessMode: "unrestricted" as SessionSettingsDraft["accessMode"],
  }).invalidField, "accessMode");
});

test("changing a session connection clears the old reference until the user re-enters it", () => {
  for (const [field, value] of [
    ["baseUrl", "https://new.example.test/v1"],
    ["providerProfile", "lm_studio"],
  ] as const) {
    const state = createSessionSettingsState();
    reconcileSessionSettings(state, TARGET, { ...VALUES, apiKeyEnv: "OLD_KEY" });
    updateSessionSettingsDraft(state, TARGET, field, value);
    assert.equal(state.draft?.apiKeyEnv, "");
    const request = beginSessionSettingsMutation(state, TARGET);
    assert.equal(request?.draft.apiKeyEnv, "");
    assert.ok(request);
    finishSessionSettingsMutation(state, request, { succeeded: false, target: TARGET, values: VALUES });
    updateSessionSettingsDraft(state, TARGET, "apiKeyEnv", "OLD_KEY");
    assert.equal(beginSessionSettingsMutation(state, TARGET)?.draft.apiKeyEnv, "OLD_KEY");
  }
});

test("same session target URL spelling and model edits retain its credential reference", () => {
  const state = createSessionSettingsState();
  reconcileSessionSettings(state, TARGET, { ...VALUES, apiKeyEnv: "OLD_KEY" });
  updateSessionSettingsDraft(state, TARGET, "baseUrl", `${VALUES.baseUrl}/`);
  updateSessionSettingsDraft(state, TARGET, "model", "another-model");
  assert.equal(state.draft?.apiKeyEnv, "OLD_KEY");
});

test("clearing a numeric override remains a valid dirty payload for Rust to restore inheritance", () => {
  const state = createSessionSettingsState();
  reconcileSessionSettings(state, TARGET, VALUES);
  assert.equal(updateSessionSettingsDraft(state, TARGET, "contextWindow", ""), true);
  assert.equal(state.validation?.ok, true);
  assert.equal(sessionSettingsApplyEnabled(state), true);
  const request = beginSessionSettingsMutation(state, TARGET);
  assert.ok(request);
  assert.equal(request.draft.contextWindow, "");
});

test("stale input targets cannot edit another root or another settings revision", () => {
  const state = createSessionSettingsState();
  reconcileSessionSettings(state, TARGET, VALUES);
  assert.equal(updateSessionSettingsDraft(
    state,
    { ...TARGET, rootSessionId: "root-b" },
    "model",
    "must-not-leak",
  ), false);
  assert.equal(updateSessionSettingsDraft(
    state,
    { ...TARGET, settingsRevision: "9007199254740994" },
    "model",
    "must-not-leak",
  ), false);
  assert.equal(state.draft?.model, VALUES.model);
  assert.equal(sameSessionSettingsTarget(TARGET, { ...TARGET }), true);
  assert.equal(sameSessionSettingsTarget(TARGET, { ...TARGET, runtimeOwnerToken: "runtime-b" }), false);
});

test("same-root polling retains a dirty draft while a different root cannot inherit it", () => {
  const state = createSessionSettingsState();
  reconcileSessionSettings(state, TARGET, VALUES);
  updateSessionSettingsDraft(state, TARGET, "model", "browser-draft");
  const dirtyRevision = state.draftRevision;

  assert.equal(reconcileSessionSettings(state, { ...TARGET }, {
    ...VALUES,
    model: "poll-value-without-a-new-revision",
  }), true);
  assert.equal(state.draft?.model, "browser-draft");
  assert.equal(state.draftRevision, dirtyRevision);

  const runtimeTarget = { ...TARGET, runtimeOwnerToken: "tree:41" };
  assert.equal(reconcileSessionSettings(state, runtimeTarget, VALUES), true);
  assert.deepEqual(state.owner, runtimeTarget);
  assert.equal(state.draft?.model, "browser-draft");
  assert.equal(state.dirty, true);
  assert.equal(state.draftRevision, dirtyRevision);

  const revisedTarget = { ...TARGET, settingsRevision: "9007199254740994" };
  assert.equal(reconcileSessionSettings(state, revisedTarget, {
    ...VALUES,
    model: "server-rebased",
  }), true);
  assert.deepEqual(state.owner, runtimeTarget, "a changed canonical baseline leaves the draft stale");
  assert.equal(state.dirty, true);
  assert.equal(state.draft?.model, "browser-draft");
  assert.equal(state.baseline?.model, VALUES.model);

  const otherRoot = {
    ...revisedTarget,
    rootSessionId: "root-b",
    settingsRevision: "1",
    runtimeOwnerToken: "runtime-b",
  };
  assert.equal(reconcileSessionSettings(state, otherRoot, {
    ...VALUES,
    model: "root-b-model",
  }), false);
  assert.equal(state.dirty, false);
  assert.equal(state.draft?.model, "root-b-model");
  assert.notEqual(state.draft?.model, "browser-draft");
});

test("mutation settlement is fenced by active token, exact target, and draft revision", () => {
  const state = createSessionSettingsState();
  reconcileSessionSettings(state, TARGET, VALUES);
  assert.equal(beginSessionSettingsMutation(state, TARGET), null, "a clean draft is not applied");

  updateSessionSettingsDraft(state, TARGET, "model", "next-model");
  const first = beginSessionSettingsMutation(state, TARGET);
  assert.ok(first);
  assert.equal(first.token, 1n);
  assert.equal(Object.isFrozen(first.target), true);
  assert.equal(Object.isFrozen(first.draft), true);
  assert.equal(sessionSettingsMutationPending(state), true);
  assert.equal(beginSessionSettingsMutation(state, TARGET), null, "the lane is single-flight");

  updateSessionSettingsDraft(state, TARGET, "model", "edited-during-apply");
  assert.equal(finishSessionSettingsMutation(state, first, {
    succeeded: true,
    target: { ...TARGET, settingsRevision: "9007199254740994" },
    values: { ...VALUES, model: "next-model" },
  }), false);
  assert.equal(state.draft?.model, "edited-during-apply");
  assert.equal(state.dirty, true);
  assert.equal(sessionSettingsMutationPending(state), false);

  const second = beginSessionSettingsMutation(state, TARGET);
  assert.ok(second);
  assert.equal(second.token, 2n);
  assert.equal(finishSessionSettingsMutation(state, second, {
    succeeded: true,
    target: { ...TARGET, rootSessionId: "root-b", settingsRevision: "1" },
    values: { ...VALUES, model: "wrong-root" },
  }), false);
  assert.equal(state.draft?.model, "edited-during-apply");

  const third = beginSessionSettingsMutation(state, TARGET);
  assert.ok(third);
  const committedTarget = {
    ...TARGET,
    settingsRevision: "9007199254740994",
    configGeneration: "9007199254740995",
  };
  const canonicalValues = {
    ...VALUES,
    baseUrl: "http://127.0.0.1:1234/v1",
    model: "edited-during-apply",
    accessMode: "full_access" as const,
  };
  assert.equal(finishSessionSettingsMutation(state, third, {
    succeeded: true,
    target: committedTarget,
    values: canonicalValues,
  }), true);
  assert.deepEqual(state.owner, committedTarget);
  assert.deepEqual(state.baseline, canonicalValues);
  assert.deepEqual(state.draft, canonicalValues);
  assert.equal(state.dirty, false);
  assert.equal(state.validation?.ok, true);
  assert.equal(finishSessionSettingsMutation(state, third, {
    succeeded: true,
    target: committedTarget,
    values: canonicalValues,
  }), false, "a settled token is stale");
});

function sessionEditor() {
  const view = desktopState({ overlay: "session_settings", workspace_path: TARGET.workspacePath, session_settings: {
    available: true, target: TARGET, base_url: VALUES.baseUrl, api_key_env: VALUES.apiKeyEnv, model: VALUES.model,
    provider_profile: VALUES.providerProfile, access_mode: VALUES.accessMode, context_window: VALUES.contextWindow,
    context_window_inherited: false, provider_mutation_enabled: true, access_mutation_enabled: true, unavailable_reason: "",
  } }, TARGET.rootSessionId);
  const calls: MutationCall[] = [];
  const context = actionContext(view, calls);
  const click = (id: string) => dispatchAction(id, context, { index: -1, value: "" });
  return { view, calls, context, state: context.uiState.sessionSettings, click };
}

test("accepted failures preserve the draft, and discard/clear cannot leak it", async () => {
  const { state, calls, click } = sessionEditor();
  reconcileSessionSettings(state, TARGET, VALUES);
  updateSessionSettingsDraft(state, TARGET, "accessMode", "full_access");
  const request = beginSessionSettingsMutation(state, TARGET);
  assert.ok(request);
  await click("discard-session-settings");
  await click("open-preferences-from-session-settings");
  assert.equal(state.dirty, true);
  assert.equal(state.draft?.accessMode, "full_access");
  assert.equal(calls.length, 0);
  assert.equal(finishSessionSettingsMutation(state, request, {
    succeeded: false,
    target: { ...TARGET },
    values: VALUES,
  }), true);
  assert.equal(state.draft?.accessMode, "full_access");
  assert.equal(state.dirty, true);
  await click("open-preferences-from-session-settings");
  assert.equal(calls.length, 0);
  await click("discard-session-settings");
  assert.deepEqual(state.draft, VALUES);
  assert.equal(state.dirty, false);

  await click("open-preferences-from-session-settings");
  assert.deepEqual(calls, [{ name: "show_config_editor", args: undefined }]);
  clearSessionSettings(state);
  assert.equal(state.owner, null);
  assert.equal(state.baseline, null);
  assert.equal(state.draft, null);
  assert.equal(state.validation, null);
});

test("closing dirty settings rechecks the chat and waits for successful closure before clearing the draft", async () => {
  const { state, context, view, calls, click } = sessionEditor();
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const sent: string[] = [];
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: {
    invoke: async (name: string) => {
      sent.push(name);
      return sent.length === 1 ? view : { ...view, overlay: "none" };
    },
  } } });
  try {
    reconcileSessionSettings(state, TARGET, VALUES);
    updateSessionSettingsDraft(state, TARGET, "model", "unsaved");
    await click("close-overlay");
    assert.equal(calls.length, 0);
    assert.deepEqual(context.uiState.pendingLocalConfirmation, { kind: "session_settings_close", expectedTarget: TARGET });
    view.session_settings.target = { ...TARGET, rootSessionId: "root-b" };
    await click("confirm-session-settings-discard-close");
    assert.equal(sent.length, 0);
    assert.equal(state.draft?.model, "unsaved");
    view.session_settings.target = TARGET;
    await click("confirm-session-settings-discard-close");
    assert.equal(state.draft?.model, "unsaved");
    assert.match(context.uiState.localConfirmationDecisionError ?? "", /閉じられません/);
    const retry = click("confirm-session-settings-discard-close");
    await click("confirm-session-settings-discard-close");
    await retry;
    assert.deepEqual(sent, ["close_overlay", "close_overlay"]);
    assert.equal(state.owner, null);
    assert.equal(state.draft, null);
    assert.equal(context.uiState.pendingLocalConfirmation, null);
  } finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else delete (globalThis as Record<string, unknown>).window;
  }
});
