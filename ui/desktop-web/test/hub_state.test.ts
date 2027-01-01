import assert from "node:assert/strict";
import test from "node:test";

import { renderHubOverlay, renderManagedAiConnection, aiConnectionManaged } from "../src/hub_render.ts";
import { synchronizeHubControlValues } from "../src/hub_dom.ts";
import {
  acceptHubProjection, createHubUiState, editHubField, hubCanSave,
  hubCanSetRouteMode, hubDraftHasChanges, hubDraftTargetIsCurrent, hubExecutionRoute, hubRouteModeBlocker, hubSaveFeedback, hubSelectionError, hubSelectionFromDraft,
  hubModelChoice,
  type HubProjection,
} from "../src/hub_state.ts";

function projection(overrides: Partial<HubProjection> = {}): HubProjection {
  return {
    settings_revision: "1", connection_generation: "1", status: "connected",
    endpoint: "http://127.0.0.1:9470", label: "Desktop", hub_id: "hub-a",
    catalog: {
      hub_id: "hub-a", software_version: "0.1.0", revision: "7", changes: [],
      models: [
        { id: "model-a", label: "Model A", capabilities: ["tools"] },
        { id: "model-b", label: "Model B", capabilities: ["vision"] },
      ],
    },
    main_review: null, side_chat_review: null, approve_review: null,
    main_confirmation: "unconfirmed", side_chat_confirmation: "unconfirmed", approve_confirmation: "unconfirmed", error: null,
    main_mode: "direct", side_chat_mode: "direct", approve_mode: "direct", active_main: null, active_side_chat: null, active_approve: null,
    can_enable_main_hub: true, can_enable_side_chat_hub: true, can_enable_approve_hub: true,
    can_change_main_mode: true, can_change_side_chat_mode: true, can_change_approve_mode: true,
    ...overrides,
  };
}

test("a Hub refresh syncs the other model choices without replacing the focused selection", () => {
  const local = createHubUiState();
  acceptHubProjection(local, projection({ main_mode: "hub", side_chat_mode: "hub", approve_mode: "hub" }));
  const roles = ["main", "side_chat", "approve"] as const;
  for (const role of roles) editHubField(local, role + ":choice", role === "main" ? "model-a" : "model-b", false);
  const fields = roles.map(role => {
    const html = renderManagedAiConnection(local, role);
    const id = "ai-" + role + "-model";
    assert.ok(html.includes('id="' + id + '"') && html.includes('data-hub-field="' + role + ':choice"'));
    return { tagName: "SELECT", id, dataset: { hubField: role + ":choice" }, value: hubModelChoice(local, role) };
  });
  const doc = { activeElement: null as object | null };
  const controls = fields.map(field => ({ ...field, value: "", ownerDocument: doc }));
  const current = {
    querySelector: (selector: string) => controls.find(control => selector === "#" + control.id) ?? null,
  } as unknown as HTMLElement;
  const next = {
    querySelectorAll: (selector: string) => selector === "[data-hub-field]" ? fields : [],
  } as unknown as HTMLElement;
  const previous = Object.getOwnPropertyDescriptor(globalThis, "CSS");
  Object.defineProperty(globalThis, "CSS", { configurable: true, value: { escape: (value: string) => value } });
  try {
    doc.activeElement = controls[1];
    controls[1].value = "model-a";
    synchronizeHubControlValues(current, next);
    assert.deepEqual(controls.map(control => control.value), ["model-a", "model-a", "model-b"]);
    doc.activeElement = null;
    synchronizeHubControlValues(current, next);
    assert.deepEqual(controls.map(control => control.value), ["model-a", "model-b", "model-b"]);
  } finally {
    if (previous) Object.defineProperty(globalThis, "CSS", previous);
    else Reflect.deleteProperty(globalThis, "CSS");
  }
});

test("missing role defaults explain the Hub setup instead of rejecting an untouched empty choice", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection());
  for (const role of ["main", "side_chat", "approve"] as const) {
    assert.equal(hubCanSave(state, role), false);
    assert.match(hubSaveFeedback(state, role), /標準モデル.*ありません/);
    assert.doesNotMatch(hubSaveFeedback(state, role), /利用候補のモデルを1つ以上/);
  }
  assert.match(renderManagedAiConnection(state, "approve"), /Mainのモデルを使います/);
});

test("join/default confirmation retires the resolved Hub form error without changing the model dropdown", () => {
  for (const context of ["connection", "main", "side_chat"] as const) {
    const local = createHubUiState();
    acceptHubProjection(local, projection({ status: "disconnected", main_mode: "hub", side_chat_mode: "hub" }));
    local.error = "接続とモデル選択を確認してください。";
    local.errorCode = context === "connection" ? "unavailable" : "review_required";
    local.errorContext = context;
    const selection = { allowed_model_ids: ["model-a"], preferred_model_id: "model-a",
      required_capabilities: ["tools"], wait_policy: "wait_for_preferred" as const, affinity_turns: 1 };
    const review = { hub_id: "hub-a", reviewed_revision: "7", selection };
    const connected = projection({ settings_revision: "2", connection_generation: "2",
      main_mode: "hub", side_chat_mode: "hub", main_review: review, side_chat_review: review,
      main_uses_default: true, side_chat_uses_default: true,
      main_confirmation: "confirmed", side_chat_confirmation: "confirmed" });
    assert.equal(acceptHubProjection(local, connected), true);
    assert.equal(local.error, "");
    assert.equal(local.errorCode, null);
    assert.equal(local.errorContext, null);
    assert.equal(hubModelChoice(local, "main"), ":hub-default");
    assert.equal(hubCanSave(local, "main"), false);
    assert.equal(hubExecutionRoute(connected, "main")!.blockedReason, null);
    assert.match(renderManagedAiConnection(local, "main"), /保存済み/);
  }
});

test("polling retains unresolved catalog reviews, other-context errors and failed edits", () => {
  for (const unresolved of ["catalog", "other_context", "edited", "unchanged", "storage", "validation"] as const) {
    const local = createHubUiState();
    const before = projection({ main_confirmation: unresolved === "unchanged" ? "confirmed" : "unconfirmed" });
    acceptHubProjection(local, before);
    local.error = "この選択を保存できませんでした。";
    local.errorCode = unresolved === "storage" ? "settings_unavailable"
      : unresolved === "validation" ? "invalid_selection" : "review_required";
    local.errorContext = "main";
    if (unresolved === "edited") editHubField(local, "main:choice", "model-a", false);
    acceptHubProjection(local, { ...before,
      main_confirmation: unresolved === "catalog" ? "review_required"
        : unresolved === "other_context" ? "unconfirmed" : "confirmed",
      side_chat_confirmation: "confirmed",
      error: unresolved === "catalog" ? "review_required" : null,
    });
    assert.equal(local.error, "この選択を保存できませんでした。");
    assert.equal(local.errorContext, "main");
  }
});

test("choosing the Hub default changes only Main and rejects stale replacement choices", () => {
  const local = createHubUiState();
  const recommended = { allowed_model_ids: ["model-a"], preferred_model_id: "model-a", required_capabilities: ["tools"],
    wait_policy: "allow_selected_fallback" as const, affinity_turns: 3 };
  acceptHubProjection(local, projection({ recommended_main_selection: recommended }));
  assert.equal(local.projection!.main_mode, "direct");
  assert.equal(local.projection!.main_review, null);
  assert.deepEqual(local.drafts.main.selection.allowed_model_ids, []);
  const side = structuredClone(local.drafts.side_chat);
  const approve = structuredClone(local.drafts.approve);
  editHubField(local, "main:choice", ":hub-default", false);
  assert.equal(hubModelChoice(local, "main"), ":hub-default");
  assert.deepEqual(local.drafts.main.selection, recommended);
  assert.equal(local.drafts.main.dirty, true);
  assert.equal(hubCanSave(local, "main"), true);
  assert.equal(hubCanSetRouteMode(local, "main", "hub"), false);
  assert.equal(local.projection!.main_mode, "direct");
  assert.deepEqual(local.drafts.side_chat, side);
  assert.deepEqual(local.drafts.approve, approve);
  acceptHubProjection(local, projection({ status: "stale", recommended_main_selection: null, connection_generation: "2" }));
  editHubField(local, "main:choice", "model-b", false);
  assert.equal(hubCanSave(local, "main"), false);
  assert.deepEqual(local.drafts.main.selection, recommended);
});

test("retained route commands require independent confirmation and retain explicit Direct recovery", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection());
  assert.equal(hubCanSetRouteMode(state, "main", "hub"), false);
  assert.match(hubRouteModeBlocker(state, "main", "hub")!, /確認・保存/);
  acceptHubProjection(state, projection({ main_confirmation: "confirmed" }));
  assert.equal(hubCanSetRouteMode(state, "main", "hub"), true);
  assert.equal(hubCanSetRouteMode(state, "side_chat", "hub"), false);
  editHubField(state, "main:choice", "model-a", false);
  assert.equal(hubCanSetRouteMode(state, "main", "hub"), false, "unsaved review cannot silently become the active route");
  acceptHubProjection(state, projection({ main_mode: "hub", status: "disconnected", main_confirmation: "unconfirmed" }));
  assert.equal(hubCanSetRouteMode(state, "main", "direct"), true);
  assert.equal(state.projection!.main_mode, "hub", "disconnect does not select Direct");
  assert.equal(state.drafts.main.selection.preferred_model_id, "model-a");
});

test("backend route eligibility blocks unsupported or active contexts without locking the other channel", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection({
    main_confirmation: "confirmed", side_chat_confirmation: "confirmed",
    can_enable_main_hub: false,
  }));
  assert.equal(hubCanSetRouteMode(state, "main", "hub"), false);
  assert.equal(hubCanSetRouteMode(state, "side_chat", "hub"), true);
  acceptHubProjection(state, projection({
    main_mode: "hub", main_confirmation: "confirmed", side_chat_confirmation: "confirmed",
    can_change_main_mode: false, active_main: { turn_id: "turn-a", phase: "waiting", logical_model_id: null },
  }));
  assert.equal(hubCanSetRouteMode(state, "main", "direct"), false);
  assert.match(hubRouteModeBlocker(state, "main", "direct")!, /待機・実行/);
  assert.equal(hubCanSetRouteMode(state, "side_chat", "hub"), true);
});

test("runtime labels distinguish preferred versus allocated model and never present Direct as Hub fallback", () => {
  const state = projection({ main_mode: "hub", main_confirmation: "confirmed",
    main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: {
      allowed_model_ids: ["model-a", "model-b"], preferred_model_id: "model-a",
      required_capabilities: [], wait_policy: "allow_selected_fallback", affinity_turns: 1,
    } },
  });
  assert.equal(hubExecutionRoute(state, "side_chat"), null);
  assert.equal(hubExecutionRoute(state, "main")!.modelLabel, "優先モデル: Model A");
  state.active_main = { turn_id: "turn-a", phase: "waiting", logical_model_id: null };
  assert.equal(hubExecutionRoute(state, "main")!.phaseLabel, "Hubの実行枠を待っています");
  state.active_main = { turn_id: "turn-a", phase: "running", logical_model_id: "model-b" };
  assert.equal(hubExecutionRoute(state, "main")!.modelLabel, "使用中: Model B");
  assert.equal(hubExecutionRoute(state, "main")!.phaseLabel, null, "existing run phase keeps detailed tool/provider progress");
  state.status = "disconnected";
  assert.equal(hubExecutionRoute(state, "main")!.blockedReason, null, "an admitted active turn keeps its captured route");
  state.active_main = null;
  assert.match(hubExecutionRoute(state, "main")!.blockedReason!, /Hubのまま/);
});

test("Hub polling preserves an edited selection and its original revision until explicit refresh", () => {
  const state = createHubUiState();
  const first = projection();
  acceptHubProjection(state, first);
  editHubField(state, "main:choice", "model-a", false);
  const target = structuredClone(state.drafts.main.target);
  assert.equal(hubCanSave(state, "main"), true);
  const newer = projection({ catalog: { ...first.catalog!, revision: "8" } });
  acceptHubProjection(state, newer);
  assert.deepEqual(state.drafts.main.target, target);
  assert.equal(state.drafts.main.selection.preferred_model_id, "model-a");
  assert.equal(hubCanSave(state, "main"), false);
  assert.match(renderManagedAiConnection(state, "main"), /モデル情報が更新されました/);
  acceptHubProjection(state, newer, { refreshTargets: true });
  assert.equal(hubCanSave(state, "main"), true);
  assert.equal(state.drafts.main.target!.expectedCatalogRevision, "8");
  assert.equal(state.drafts.main.selection.preferred_model_id, "model-a");
});

test("an acknowledged local save advances only the untouched draft settings baseline", () => {
  const state = createHubUiState();
  const before = projection();
  acceptHubProjection(state, before);
  editHubField(state, "main:choice", "model-a", false);
  editHubField(state, "side_chat:choice", "model-b", false);
  const side = structuredClone(state.drafts.side_chat);
  acceptHubProjection(state, projection({
    settings_revision: "2", main_confirmation: "confirmed",
    main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) },
  }), { savedContext: "main", localSave: { before, context: "main", kind: "review" } });
  assert.equal(state.drafts.main.dirty, false);
  assert.deepEqual(state.drafts.side_chat, { ...side, target: { ...side.target, expectedSettingsRevision: "2" } });
  assert.equal(hubCanSave(state, "side_chat"), true);
  assert.equal(hubCanSave(state, "main"), false);
  assert.deepEqual(state.drafts.side_chat.selection.allowed_model_ids, ["model-b"]);
  assert.equal(state.projection!.side_chat_confirmation, "unconfirmed");
});

test("local save receipt survives a passive poll arriving before the command result", () => {
  const state = createHubUiState();
  const before = projection();
  acceptHubProjection(state, before);
  editHubField(state, "main:choice", "model-a", false);
  editHubField(state, "side_chat:choice", "model-b", false);
  const after = projection({ settings_revision: "2", side_chat_confirmation: "confirmed",
    side_chat_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.side_chat.selection) } });
  acceptHubProjection(state, after);
  assert.equal(hubCanSave(state, "main"), false, "passive projection alone never rebases");
  acceptHubProjection(state, after, { savedContext: "side_chat", localSave: { before, context: "side_chat", kind: "review" } });
  assert.equal(hubCanSave(state, "main"), true);
  assert.equal(state.drafts.main.dirty, true);
  assert.deepEqual(state.drafts.main.selection.allowed_model_ids, ["model-a"]);
});

test("a newer catalog poll cannot be rolled back by a delayed local save receipt", () => {
  const state = createHubUiState();
  const before = projection({ connection_generation: "2" });
  acceptHubProjection(state, before);
  editHubField(state, "main:choice", "model-a", false);
  editHubField(state, "side_chat:choice", "model-b", false);
  editHubField(state, "approve:choice", "model-b", false);
  const drafts = structuredClone(state.drafts);
  const receipt = { ...before, settings_revision: "2", main_confirmation: "confirmed" as const,
    main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) } };
  const newer = { ...receipt, main_confirmation: "review_required" as const,
    catalog: { ...before.catalog!, revision: "8" }, can_enable_main_hub: false };
  acceptHubProjection(state, newer);
  assert.equal(acceptHubProjection(state, receipt, {
    savedContext: "main", localSave: { before, context: "main", kind: "review" },
  }), false);
  assert.equal(state.projection, newer);
  assert.deepEqual(state.drafts, drafts);
  assert.equal(state.projection!.main_confirmation, "review_required");
  assert.equal(hubCanSave(state, "main"), false);
  assert.equal(hubCanSave(state, "side_chat"), false);
  assert.match(hubSaveFeedback(state, "side_chat"), /モデル情報が更新されました/);
  acceptHubProjection(state, newer, { refreshTargets: true });
  assert.equal(hubCanSave(state, "side_chat"), true);
  assert.equal(state.drafts.side_chat.selection.preferred_model_id, "model-b");
});

test("a delayed local save receipt cannot replace newer same-revision lifecycle or runtime state", () => {
  for (const update of ["stale", "unauthorized", "main_running", "side_running", "approve_running", "other_confirmation"] as const) {
    const state = createHubUiState();
    const before = projection({ connection_generation: "2" });
    acceptHubProjection(state, before);
    editHubField(state, "main:choice", "model-a", false);
    editHubField(state, "side_chat:choice", "model-b", false);
    editHubField(state, "approve:choice", "model-b", false);
    const drafts = structuredClone(state.drafts);
    const receipt = { ...before, settings_revision: "2", main_confirmation: "confirmed" as const,
      main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) } };
    const newer = structuredClone(receipt);
    if (update === "stale") { newer.status = "stale"; newer.error = "unavailable"; }
    if (update === "unauthorized") { newer.status = "error"; newer.error = "unauthorized"; }
    if (update === "main_running") newer.active_main = { turn_id: "main-turn", phase: "running", logical_model_id: "model-a" };
    if (update === "side_running") newer.active_side_chat = { turn_id: "side-turn", phase: "running", logical_model_id: "model-b" };
    if (update === "approve_running") newer.active_approve = { turn_id: "approve-turn", phase: "running", logical_model_id: "model-b" };
    if (update === "other_confirmation") newer.side_chat_confirmation = "confirmed";
    acceptHubProjection(state, newer);
    assert.equal(acceptHubProjection(state, receipt, {
      savedContext: "main", localSave: { before, context: "main", kind: "review" },
    }), false, update);
    assert.equal(state.projection, newer, update);
    assert.deepEqual(state.drafts, drafts, update);
    assert.equal(hubCanSave(state, "side_chat"), false, update);
  }
});

test("role-specific defaults keep Main, Sub and Approve independent and never configure Approve implicitly", () => {
  const local = createHubUiState();
  const selection = (id: string, capabilities: string[] = []) => ({ allowed_model_ids: [id], preferred_model_id: id,
    required_capabilities: capabilities, wait_policy: "wait_for_preferred" as const, affinity_turns: 1 });
  acceptHubProjection(local, projection({ recommended_main_selection: selection("model-a", ["tools"]),
    recommended_side_chat_selection: selection("model-b"), recommended_approve_selection: selection("model-b") }));
  assert.equal(local.projection!.approve_review, null);
  assert.equal(hubModelChoice(local, "approve"), "");
  assert.match(renderManagedAiConnection(local, "approve"), /未設定（Mainのモデルを使用）/);
  for (const context of ["main", "side_chat", "approve"] as const) editHubField(local, `${context}:choice`, ":hub-default", false);
  assert.equal(local.drafts.main.selection.preferred_model_id, "model-a");
  assert.equal(local.drafts.side_chat.selection.preferred_model_id, "model-b");
  assert.equal(local.drafts.approve.selection.preferred_model_id, "model-b");
  assert.deepEqual(local.drafts.approve.selection.required_capabilities, []);
  assert.equal(hubCanSave(local, "approve"), true);
  assert.match(renderManagedAiConnection(local, "approve"), /data-action="hub-save-approve"/);
  assert.doesNotMatch(renderManagedAiConnection(local, "approve"), /Approveは未設定/);
  acceptHubProjection(local, { ...local.projection!, recommended_approve_selection: selection("model-a") });
  assert.equal(local.drafts.approve.selection.preferred_model_id, "model-b", "a passive recommendation does not replace the edited choice");
});

test("Approve review failure and a removed saved model retain the explicit selection instead of Main inheritance", () => {
  const local = createHubUiState();
  const review = { hub_id: "hub-a", reviewed_revision: "7", selection: { allowed_model_ids: ["removed"], preferred_model_id: "removed",
    required_capabilities: [], wait_policy: "wait_for_preferred" as const, affinity_turns: 1 } };
  acceptHubProjection(local, projection({ approve_review: review, approve_confirmation: "review_required", approve_mode: "hub" }));
  const html = renderManagedAiConnection(local, "approve");
  assert.match(html, /選択済みモデルが削除されています/);
  assert.doesNotMatch(html, /未設定（Main|Approveは未設定/);
  assert.equal(hubCanSave(local, "approve"), false);
  assert.match(hubExecutionRoute(local.projection, "approve")!.blockedReason!, /再確認・保存/);
});

test("an Approve acknowledgement advances both edited chat baselines while preserving their models and catalog targets", () => {
  const local = createHubUiState();
  const before = projection();
  acceptHubProjection(local, before);
  editHubField(local, "main:choice", "model-a", false);
  editHubField(local, "side_chat:choice", "model-b", false);
  editHubField(local, "approve:choice", "model-b", false);
  const main = structuredClone(local.drafts.main), side = structuredClone(local.drafts.side_chat);
  const after = projection({ settings_revision: "2", approve_confirmation: "confirmed",
    approve_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(local.drafts.approve.selection) } });
  acceptHubProjection(local, after, { savedContext: "approve", localSave: { before, context: "approve", kind: "review" } });
  assert.equal(local.drafts.approve.dirty, false);
  assert.deepEqual(local.drafts.main, { ...main, target: { ...main.target!, expectedSettingsRevision: "2" } });
  assert.deepEqual(local.drafts.side_chat, { ...side, target: { ...side.target!, expectedSettingsRevision: "2" } });
  assert.equal(hubCanSave(local, "main"), true);
  assert.equal(hubCanSave(local, "side_chat"), true);
  assert.equal(hubCanSave(local, "approve"), false);
});

test("a local review acknowledgement may confirm only its own pre-acknowledgement poll", () => {
  const state = createHubUiState();
  const before = projection({ connection_generation: "2", can_enable_main_hub: false });
  acceptHubProjection(state, before);
  editHubField(state, "main:choice", "model-a", false);
  editHubField(state, "side_chat:choice", "model-b", false);
  const receipt = { ...before, settings_revision: "2", main_confirmation: "confirmed" as const, can_enable_main_hub: true,
    main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) } };
  acceptHubProjection(state, { ...receipt, main_confirmation: "unconfirmed", can_enable_main_hub: false });
  assert.equal(hubCanSave(state, "side_chat"), false);
  assert.equal(acceptHubProjection(state, receipt, {
    savedContext: "main", localSave: { before, context: "main", kind: "review" },
  }), true);
  assert.equal(state.projection!.main_confirmation, "confirmed");
  assert.equal(state.drafts.main.dirty, false);
  assert.equal(state.drafts.side_chat.dirty, true);
  assert.equal(hubCanSave(state, "side_chat"), true);
});

test("local save receipt does not rebase external settings, catalog changes, connection ABA, or an already-stale draft", () => {
  for (const conflict of ["external_revision", "catalog", "catalog_content", "connection_aba", "other_review", "mode", "stale_draft"] as const) {
    const state = createHubUiState();
    const before = projection();
    acceptHubProjection(state, before);
    editHubField(state, "main:choice", "model-a", false);
    editHubField(state, "side_chat:choice", "model-b", false);
    if (conflict === "stale_draft") state.drafts.side_chat.target!.expectedSettingsRevision = "0";
    const target = structuredClone(state.drafts.side_chat.target);
    const after = projection({ settings_revision: "2", main_confirmation: "confirmed",
      main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) } });
    if (conflict === "external_revision") after.settings_revision = "3";
    if (conflict === "catalog") after.catalog!.revision = "8";
    if (conflict === "catalog_content") after.catalog!.models[0].label = "更新された表示名";
    if (conflict === "connection_aba") after.connection_generation = "3";
    if (conflict === "mode") after.side_chat_mode = "hub";
    if (conflict === "other_review") after.side_chat_review = { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) };
    acceptHubProjection(state, after, { savedContext: "main", localSave: { before, context: "main", kind: "review" } });
    assert.deepEqual(state.drafts.side_chat.target, target, conflict);
    assert.equal(hubCanSave(state, "side_chat"), false, conflict);
  }
});

test("unchanged confirmed selection is saved, edits reverted to the saved value do not enable save, reconnect still requires review", () => {
  const state = createHubUiState();
  const first = projection();
  acceptHubProjection(state, first);
  editHubField(state, "main:choice", "model-a", false);
  const saved = projection({ settings_revision: "2", main_confirmation: "confirmed",
    main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: structuredClone(state.drafts.main.selection) } });
  acceptHubProjection(state, saved, { savedContext: "main" });
  assert.equal(hubCanSave(state, "main"), false);
  assert.match(hubSaveFeedback(state, "main"), /保存済み/);
  assert.match(renderManagedAiConnection(state, "main"), /data-action="hub-save-main"[^>]*disabled>モデル選択を保存/);
  editHubField(state, "main:choice", "model-b", false);
  assert.equal(hubCanSave(state, "main"), true);
  editHubField(state, "main:choice", "model-a", false);
  assert.equal(hubDraftHasChanges(state, "main"), false);
  assert.equal(hubCanSave(state, "main"), false);
  acceptHubProjection(state, { ...saved, main_confirmation: "unconfirmed" });
  assert.equal(hubCanSave(state, "main"), true);
  assert.match(hubSaveFeedback(state, "main"), /現在のHubでは未確認/);
});

test("stale draft guidance distinguishes settings changes from catalog and connection changes", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection());
  editHubField(state, "main:choice", "model-a", false);
  acceptHubProjection(state, projection({ settings_revision: "2" }));
  assert.match(hubSaveFeedback(state, "main"), /別の設定変更/);
  assert.doesNotMatch(hubSaveFeedback(state, "main"), /モデル情報が更新/);
  acceptHubProjection(state, projection({ settings_revision: "2", connection_generation: "2" }));
  assert.match(hubSaveFeedback(state, "main"), /接続状態が変わりました/);
});

function savedRoleSelections(usesDefault = false): HubProjection {
  const saved = projection();
  for (const role of ["main", "side_chat", "approve"] as const) {
    const selection = { allowed_model_ids: ["model-a"], preferred_model_id: "model-a",
      required_capabilities: [], wait_policy: "wait_for_preferred" as const, affinity_turns: 1 };
    saved[`${role}_review`] = { hub_id: "hub-a", reviewed_revision: "7", selection };
    saved[`${role}_confirmation`] = "confirmed";
    saved[`${role}_uses_default`] = usesDefault;
    saved[`recommended_${role}_selection`] = structuredClone(selection);
  }
  return saved;
}

function advanceHubOwner(saved: HubProjection, owner: "connection" | "catalog" | "settings"): HubProjection {
  const newer = structuredClone(saved);
  if (owner === "connection") newer.connection_generation = "2";
  if (owner === "catalog") newer.catalog!.revision = "8";
  if (owner === "settings") newer.settings_revision = "2";
  return newer;
}

test("Approve inheritance owns a stable region through unset, edited and saved states", () => {
  const local = createHubUiState();
  acceptHubProjection(local, projection());
  const unset = renderManagedAiConnection(local, "approve");
  assert.match(unset, /data-settings-passive="ai-approve-inheritance-slot"/);
  assert.match(unset, /Approveは未設定/);
  editHubField(local, "approve:choice", "model-a", false);
  assert.doesNotMatch(renderManagedAiConnection(local, "approve"), /Approveは未設定/);
  acceptHubProjection(local, savedRoleSelections(), { refreshTargets: true });
  const saved = renderManagedAiConnection(local, "approve");
  assert.match(saved, /data-settings-passive="ai-approve-inheritance-slot"/);
  assert.doesNotMatch(saved, /Approveは未設定/);
});

test("reverting a role choice allows its next edit after passive owner updates", () => {
  for (const role of ["main", "side_chat", "approve"] as const) {
    for (const usesDefault of [false, true]) {
      for (const owner of ["connection", "catalog", "settings"] as const) {
        const state = createHubUiState(), saved = savedRoleSelections(usesDefault);
        acceptHubProjection(state, saved);
        editHubField(state, `${role}:choice`, "model-b", false);
        assert.equal(hubCanSave(state, role), true);
        editHubField(state, `${role}:choice`, usesDefault ? ":hub-default" : "model-a", false);
        assert.equal(hubDraftHasChanges(state, role), false);
        assert.equal(hubCanSave(state, role), false);
        const newer = advanceHubOwner(saved, owner);
        acceptHubProjection(state, newer);
        editHubField(state, `${role}:choice`, "model-b", false);
        assert.equal(hubCanSave(state, role), true, `${role}/${usesDefault}/${owner}`);
        assert.equal(hubDraftTargetIsCurrent(state, role), true);
        assert.deepEqual(state.projection![`${role}_review`], saved[`${role}_review`]);
      }
    }
  }
});

test("unreverted choices and explicit/default source changes keep their original conflict target", () => {
  for (const role of ["main", "side_chat", "approve"] as const) {
    for (const choice of ["model-b", "model-a"]) {
      for (const owner of ["connection", "catalog", "settings"] as const) {
        const state = createHubUiState(), saved = savedRoleSelections(true);
        acceptHubProjection(state, saved);
        editHubField(state, `${role}:choice`, choice, false);
        assert.equal(hubDraftHasChanges(state, role), true, "an explicit choice differs even when its model matches the default");
        const target = structuredClone(state.drafts[role].target);
        acceptHubProjection(state, advanceHubOwner(saved, owner));
        assert.equal(hubCanSave(state, role), false);
        assert.deepEqual(state.drafts[role].target, target);
        assert.equal(hubModelChoice(state, role), choice);
      }
    }
  }
});

test("an invalid restored draft retains its conflict target until a valid choice is made", () => {
  for (const role of ["main", "side_chat", "approve"] as const) {
    const state = createHubUiState(), saved = savedRoleSelections();
    acceptHubProjection(state, saved);
    editHubField(state, `${role}:choice`, "model-b", false);
    // Invalid state is a validation fixture, not an editable field on the current screen.
    state.drafts[role].affinityText = "invalid";
    const target = structuredClone(state.drafts[role].target);
    acceptHubProjection(state, advanceHubOwner(saved, "connection"));
    assert.equal(state.drafts[role].affinityText, "invalid");
    assert.deepEqual(state.drafts[role].target, target);
    assert.equal(hubDraftHasChanges(state, role), true);
    assert.equal(hubCanSave(state, role), false);
    editHubField(state, `${role}:choice`, "model-a", false);
    assert.equal(hubDraftHasChanges(state, role), false);
    editHubField(state, `${role}:choice`, "model-b", false);
    assert.equal(hubCanSave(state, role), true);
  }
});

test("authentication feedback keeps the managed connection readonly without credential inputs", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection({ status: "error", error: "unauthorized", main_mode: "hub", side_chat_mode: "hub" }));
  const html = renderManagedAiConnection(state, "main");
  assert.equal(aiConnectionManaged(state), true);
  assert.match(html, /このPCの参加許可を確認できません/);
  assert.doesNotMatch(html, /トークンを確認/);
  assert.match(html, /id="ai-main-endpoint"[^>]*readonly/);
  assert.match(html, /id="ai-main-model"[^>]*disabled/);
  assert.doesNotMatch(html, /id="hub-token"|data-action="hub-connect"|hub-main-direct/);
});

test("late old generations and old settings cannot overwrite the current connection or edited draft", () => {
  const state = createHubUiState();
  const current = projection({ connection_generation: "9007199254740993", settings_revision: "8" });
  acceptHubProjection(state, current);
  editHubField(state, "main:choice", "model-a", false);
  assert.equal(acceptHubProjection(state, projection({ connection_generation: "9007199254740992", settings_revision: "9" })), false);
  assert.equal(acceptHubProjection(state, projection({ connection_generation: "9007199254740994", settings_revision: "7" })), false);
  assert.equal(state.projection, current);
  assert.deepEqual(state.drafts.main.selection.allowed_model_ids, ["model-a"]);
  acceptHubProjection(state, { ...current, connection_generation: "9007199254740994" });
  assert.equal(hubDraftTargetIsCurrent(state, "main"), false);
});

test("catalog revisions stay monotonic within one connection without blocking null catalogs or reconnects", () => {
  const state = createHubUiState();
  const accepted = () => state.projection;
  const first = projection();
  const current = { ...first, catalog: { ...first.catalog!, revision: "9007199254740993" } };
  acceptHubProjection(state, current);
  assert.equal(acceptHubProjection(state, { ...current,
    catalog: { ...current.catalog, revision: "9007199254740992" } }), false);
  assert.equal(accepted(), current);
  const disconnected = { ...current, connection_generation: "2", status: "disconnected" as const, catalog: null };
  assert.equal(acceptHubProjection(state, disconnected), true);
  assert.equal(accepted()?.catalog, null);
  assert.equal(acceptHubProjection(state, current), false, "a late catalog cannot restore a revoked connection");
  const connecting = { ...disconnected, connection_generation: "3", status: "connecting" as const };
  assert.equal(acceptHubProjection(state, connecting), true);
  const reconnected = { ...first, connection_generation: "3" };
  assert.equal(acceptHubProjection(state, reconnected), true);
  assert.equal(accepted()?.catalog?.revision, "7");
  assert.equal(acceptHubProjection(state, { ...reconnected, status: "error", catalog: null }), true);
  assert.equal(accepted()?.catalog, null, "a catalog-less lifecycle result is not an older catalog");
});

test("an explicit different-Hub connection clears both old Hub drafts", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection());
  editHubField(state, "main:choice", "model-a", false);
  editHubField(state, "side_chat:choice", "model-b", false);
  const next = projection();
  acceptHubProjection(state, { ...next, hub_id: "hub-b", catalog: { ...next.catalog!, hub_id: "hub-b" } }, { connected: true });
  assert.deepEqual(state.drafts.main.selection.allowed_model_ids, []);
  assert.deepEqual(state.drafts.side_chat.selection.allowed_model_ids, []);
  assert.equal(state.drafts.main.dirty, false);
});

test("multi-model recommendations reject incompatible capabilities, missing models and invalid affinity", () => {
  function recommendation(capabilities: string[], fallback = false, removed = false, affinity = 1) {
    const state = createHubUiState();
    const recommended_main_selection = {
      allowed_model_ids: removed ? ["model-a", "model-removed"] : ["model-a", "model-b"],
      preferred_model_id: "model-a", required_capabilities: capabilities,
      wait_policy: fallback ? "allow_selected_fallback" as const : "wait_for_preferred" as const,
      affinity_turns: affinity,
    };
    acceptHubProjection(state, projection({ recommended_main_selection }));
    editHubField(state, "main:choice", ":hub-default", false);
    assert.equal(state.drafts.main.usesDefault, true);
    return state;
  }
  const error = (state: ReturnType<typeof recommendation>) => hubSelectionError(state.drafts.main, state.projection!.catalog)!;
  assert.match(error(recommendation(["tools", "vision"])), /満たすものがありません/);
  assert.match(error(recommendation(["vision"])), /優先モデル/);
  assert.equal(hubCanSave(recommendation(["vision"], true), "main"), true);
  assert.match(error(recommendation([], true, true)), /削除/);
  assert.equal(hubSelectionFromDraft(recommendation([], false, false, 101).drafts.main), null);
});

test("retained connection command drafts survive polling and tokens never enter UI state or rendered HTML", () => {
  const state = createHubUiState();
  editHubField(state, "endpoint", "127.0.0.1:5000", false);
  editHubField(state, "label", "編集している端末", false);
  editHubField(state, "token", "secret-never-persist", false);
  acceptHubProjection(state, projection({ status: "disconnected" }));
  assert.equal(state.endpoint, "127.0.0.1:5000");
  assert.equal(state.label, "編集している端末");
  assert.doesNotMatch(JSON.stringify(state), /secret-never-persist/);
  const html = renderManagedAiConnection(state, "main");
  assert.doesNotMatch(html, /secret-never-persist/);
  assert.doesNotMatch(html, /id="hub-token"/);
});

test("Hub catalog labels and IDs are escaped in markup, and disconnected reviews cannot be saved", () => {
  const state = createHubUiState();
  const current = projection();
  current.catalog!.models[0] = { id: 'model-"<script>', label: '<img onerror="bad">', capabilities: ["tools"] };
  acceptHubProjection(state, current);
  editHubField(state, "main:choice", 'model-"<script>', false);
  const html = renderManagedAiConnection(state, "main");
  assert.doesNotMatch(html, /<script>|<img onerror/);
  assert.match(html, /&lt;img onerror=/);
  acceptHubProjection(state, { ...current, status: "disconnected" });
  assert.equal(hubCanSave(state, "main"), false);
});

test("saved models remain unverified before catalog retrieval and become missing only after a successful catalog", () => {
  const state = createHubUiState();
  acceptHubProjection(state, projection({
    status: "disconnected", catalog: null,
    main_review: { hub_id: "hub-a", reviewed_revision: "7", selection: {
      allowed_model_ids: ["saved-model"], preferred_model_id: "saved-model", required_capabilities: [],
      wait_policy: "wait_for_preferred", affinity_turns: 4,
    } },
  }));
  const disconnected = renderManagedAiConnection(state, "main");
  assert.match(disconnected, /保存済みの選択/);
  assert.doesNotMatch(disconnected, /削除されたモデル|hub-model-row is-missing/);
  assert.equal(hubCanSave(state, "main"), false);
  const current = projection();
  acceptHubProjection(state, { ...state.projection!, status: "connected", catalog: current.catalog });
  assert.match(renderManagedAiConnection(state, "main"), /選択済みモデルが削除されています/);
  assert.equal(hubCanSave(state, "main"), false);
});


test("Main and Side dropdowns preserve independent explicit/default choices across outages and polling", () => {
  const state = createHubUiState();
  const recommendation = { allowed_model_ids: ["model-a"], preferred_model_id: "model-a", required_capabilities: [], wait_policy: "wait_for_preferred" as const, affinity_turns: 3 };
  acceptHubProjection(state, projection({ main_mode: "hub", side_chat_mode: "hub", recommended_main_selection: recommendation }));
  editHubField(state, "main:choice", ":hub-default", false);
  editHubField(state, "side_chat:choice", "model-b", false);
  editHubField(state, "approve:choice", "model-a", false);
  assert.equal(hubModelChoice(state, "main"), ":hub-default");
  assert.equal(hubModelChoice(state, "side_chat"), "model-b");
  assert.deepEqual(state.drafts.main.selection, recommendation);
  const draft = structuredClone(state.drafts);
  acceptHubProjection(state, { ...state.projection!, status: "disconnected", catalog: null });
  editHubField(state, "main:choice", "model-b", false);
  assert.deepEqual(state.drafts, draft);
  assert.match(renderManagedAiConnection(state, "main"), /Hubの標準モデル/);
  assert.equal(aiConnectionManaged(state), true);
  const current = projection({ main_mode: "hub", side_chat_mode: "hub", recommended_main_selection: recommendation });
  acceptHubProjection(state, current, { refreshTargets: true });
  assert.equal(hubModelChoice(state, "side_chat"), "model-b");
  assert.equal(hubCanSave(state, "main"), true);
  assert.equal(hubCanSave(state, "side_chat"), true);
  assert.doesNotMatch(renderHubOverlay(state), /data-hub-field|hub-token/);
});

test("refreshing a changed Hub default keeps the reviewed edit fenced against external settings changes", () => {
  const state = createHubUiState();
  const selection = { allowed_model_ids:["model-a"],preferred_model_id:"model-a",required_capabilities:[],wait_policy:"wait_for_preferred" as const,affinity_turns:3 };
  const first = projection({ main_uses_default:true,side_chat_uses_default:true,recommended_main_selection:selection,recommended_side_chat_selection:selection,
    main_review:{hub_id:"hub-a",reviewed_revision:"7",selection:structuredClone(selection)},
    side_chat_review:{hub_id:"hub-a",reviewed_revision:"7",selection:structuredClone(selection)},
    main_confirmation:"confirmed",side_chat_confirmation:"confirmed" });
  acceptHubProjection(state,first);
  const changed = {...first,recommended_side_chat_selection:{...selection,allowed_model_ids:["model-b"],preferred_model_id:"model-b"}};
  acceptHubProjection(state,changed,{refreshTargets:true});
  assert.equal(state.drafts.side_chat.dirty,true);
  assert.equal(hubCanSave(state,"side_chat"),true);
  const target = structuredClone(state.drafts.side_chat.target);
  acceptHubProjection(state,{...changed,settings_revision:"2"});
  assert.deepEqual(state.drafts.side_chat.target,target);
  assert.equal(hubCanSave(state,"side_chat"),false);
  assert.equal(state.drafts.side_chat.selection.preferred_model_id,"model-b");
});
