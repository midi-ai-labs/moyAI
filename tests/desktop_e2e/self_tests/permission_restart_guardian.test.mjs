import assert from "node:assert/strict";
import test from "node:test";

import {
  PERMISSION_RESTART_GUARDIAN_RESPONSE,
  PERMISSION_RESTART_GUARDIAN_SEED_PROMPT,
  PERMISSION_RESTART_GUARDIAN_SEED_RESPONSE,
  PERMISSION_RESTART_GUARDIAN_TASK_PROMPT,
  createPermissionRestartGuardianStableRestartDecision,
  exactPermissionRestartGuardianLedger,
  permissionRestartGuardianFixtureConfig,
  permissionRestartGuardianPressureOverlapFailures,
  permissionRestartGuardianPressureFailures,
  permissionRestartGuardianRenderedTerminalFailures,
  permissionRestartGuardianReviewObserved,
  permissionRestartGuardianSeedTerminalDecision,
  permissionRestartGuardianTerminalDecision,
  permissionRestartGuardianTerminalFailures,
} from "../scenarios/permission_restart_guardian.mjs";

const SESSION_ID = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const SEED_TURN_ID = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const TASK_TURN_ID = "01ARZ3NDEKTSV4RRFFQ69G5FAX";
const ROLES = Object.freeze([
  "guardian_seed",
  "guardian_tool_initial",
  "guardian_review",
  "guardian_continuation",
]);

function responseRow(role, overrides = {}) {
  return {
    route: "responses",
    method: "POST",
    pathname: "/v1/responses",
    query_present: false,
    contract: { pass: true, role },
    response_phase: "completed",
    response_status: 200,
    ...overrides,
  };
}

function ledger() {
  return [
    {
      route: "lm_studio_models",
      method: "GET",
      response_phase: "completed",
      response_status: 200,
    },
    ...ROLES.map((role) => responseRow(role)),
  ];
}

function projection(overrides = {}) {
  return {
    run_status_key: "completed",
    task_activity_state: "idle",
    busy: false,
    agent_tree_active: false,
    post_run_refresh_pending: false,
    background_mutation_pending: false,
    async_polling_required: false,
    pending_async_operations: [],
    navigation_loading: false,
    provider_loading: false,
    overlay: "none",
    confirmation_visible: false,
    confirmation_id: null,
    composer_submit_mode: "new_request",
    can_submit: true,
    status_message: "完了",
    session_usage_label: "このチャットの累計: 42 トークン",
    session_usage_title: "完了した依頼のうち 2 / 2件を計測。入力 30、出力 12、思考分 0、合計 42 トークン。完了した依頼の累計です。",
    session_usage_state: "complete",
    draft_target: { sessionId: SESSION_ID },
    run_target: {
      sessionId: SESSION_ID,
      expectedState: {
        kind: "idle",
        latestTurnId: TASK_TURN_ID,
        admissionRevision: "7",
      },
    },
    transcript_rows: [
      { row_kind: "user", body: PERMISSION_RESTART_GUARDIAN_SEED_PROMPT },
      { row_kind: "work_summary_completed", body: "seed completed" },
      { row_kind: "assistant", body: PERMISSION_RESTART_GUARDIAN_SEED_RESPONSE },
      { row_kind: "user", body: PERMISSION_RESTART_GUARDIAN_TASK_PROMPT },
      { row_kind: "work_summary_completed", body: "task completed" },
      { row_kind: "assistant", body: PERMISSION_RESTART_GUARDIAN_RESPONSE },
    ],
    ...overrides,
  };
}

function surface(projectionOverrides = {}, surfaceOverrides = {}) {
  const value = projection(projectionOverrides);
  return {
    projection: value,
    composer: { count: 1, visible: true, run_target: structuredClone(value.run_target) },
    session_usage: {
      count: 1,
      visible: true,
      text: value.session_usage_label.trim(),
      title: value.session_usage_title,
      state: value.session_usage_state,
    },
    thread_count: 1,
    assistants: value.transcript_rows.filter((row) => row.row_kind === "assistant")
      .map((row) => ({ text: row.body, visible: true })),
    prompt: { count: 1, visible: true, enabled: true, value: "" },
    send: { count: 1, visible: true, enabled: false },
    visible_fatal_count: 0,
    visible_recoverable_error_count: 0,
    ...surfaceOverrides,
  };
}

const seedOwner = Object.freeze({
  sessionId: SESSION_ID,
  turnId: SEED_TURN_ID,
  admissionRevision: "6",
});

test("permission restart Guardian fixture selects LM Studio Responses, tools, and AutoReview", () => {
  const config = permissionRestartGuardianFixtureConfig("http://127.0.0.1:43123");
  assert.match(config, /base_url = "http:\/\/127\.0\.0\.1:43123"/);
  assert.match(config, /provider_profile = "lm_studio"/);
  assert.match(config, /supports_tools = true/);
  assert.match(config, /\[permissions\][\s\S]*access_mode = "auto_review"/);
  assert.doesNotMatch(config, /^max_retries\s*=/m);
  assert.doesNotMatch(config, /max_(?:output_)?tokens|reasoning_(?:effort|summary)|supports_reasoning|temperature|top_p|top_k|presence_penalty|frequency_penalty|seed\s*=|stop(?:_sequences)?\s*=|\[model\.extra_body_json\]/);
});

test("permission restart Guardian ledger accepts only the exact four ordered provider roles", () => {
  const exact = ledger();
  assert.equal(exactPermissionRestartGuardianLedger(exact, ROLES), true);
  assert.equal(permissionRestartGuardianReviewObserved(exact.slice(0, 4)), true);
  assert.equal(permissionRestartGuardianReviewObserved(exact), true);

  const reordered = ledger();
  [reordered[2], reordered[3]] = [reordered[3], reordered[2]];
  assert.equal(exactPermissionRestartGuardianLedger(reordered, ROLES), false);
  assert.equal(permissionRestartGuardianReviewObserved(reordered), false);

  assert.equal(exactPermissionRestartGuardianLedger([
    ...ledger(),
    responseRow("guardian_continuation"),
  ], ROLES), false);

  const rejected = ledger();
  rejected[3] = responseRow("guardian_review", {
    contract: { pass: false, role: "guardian_review" },
    response_phase: "rejected",
    response_status: 503,
  });
  assert.equal(exactPermissionRestartGuardianLedger(rejected, ROLES), false);

  const held = ledger();
  held[2] = responseRow("guardian_tool_initial", {
    response_phase: "held",
    response_status: null,
  });
  assert.equal(exactPermissionRestartGuardianLedger(held, ROLES), false);
  assert.equal(exactPermissionRestartGuardianLedger(held, ROLES, {
    heldRole: "guardian_tool_initial",
  }), true);

  assert.equal(exactPermissionRestartGuardianLedger([
    { route: "unexpected", method: "GET", response_phase: "completed", response_status: 200 },
    ...ledger(),
  ], ROLES), false);
});

test("permission restart Guardian terminal requires settled status, exact history, and revision+1 owner", () => {
  assert.deepEqual(permissionRestartGuardianTerminalFailures(surface(), seedOwner), []);

  assert.ok(permissionRestartGuardianTerminalFailures(
    surface({ busy: true }),
    seedOwner,
  ).includes("terminal-surface-not-settled"));

  assert.ok(permissionRestartGuardianTerminalFailures(surface({
    status_message: "guardian request failed: canonical user authority storage is busy",
  }), seedOwner).includes("guardian-storage-failure-visible"));

  const historyDrift = surface();
  historyDrift.projection.transcript_rows[3].body = "different task";
  assert.ok(permissionRestartGuardianTerminalFailures(
    historyDrift,
    seedOwner,
  ).includes("canonical-user-authority-conversation-mismatch"));

  const canonicalError = surface();
  canonicalError.projection.transcript_rows.splice(5, 0, {
    row_kind: "error",
    body: "guardian request failed",
  });
  assert.ok(permissionRestartGuardianTerminalFailures(
    canonicalError,
    seedOwner,
  ).includes("canonical-error-row-present"));

  assert.ok(permissionRestartGuardianTerminalFailures(surface({
    run_target: {
      sessionId: SESSION_ID,
      expectedState: {
        kind: "idle",
        latestTurnId: TASK_TURN_ID,
        admissionRevision: "8",
      },
    },
  }), seedOwner).includes("post-restart-turn-owner-mismatch"));
});

test("permission restart Guardian Chat terminal preserves missing reasoning as unmeasured", () => {
  const chatSurface = surface({
    session_usage_label: "このチャットの累計: 42 トークン（思考分は未計測）",
    session_usage_title: "完了した依頼のうち 2 / 2件を計測。入力 30、出力 12、思考分は未計測（2件すべて未報告）、合計 42 トークン。",
    session_usage_state: "partial",
  });
  assert.deepEqual(permissionRestartGuardianTerminalFailures(
    chatSurface,
    seedOwner,
    "chat_completions",
  ), []);

  const misreported = structuredClone(chatSurface);
  misreported.projection.session_usage_title = "思考分 0";
  const failures = permissionRestartGuardianTerminalFailures(
    misreported,
    seedOwner,
    "chat_completions",
  );
  assert.ok(failures.includes("session-reasoning-usage-title-mismatch"));
  assert.ok(failures.includes("session-reasoning-usage-misreported-zero"));
});

test("permission restart Guardian waits for rendered owner, usage, and the exact final assistant", () => {
  const terminal = surface();
  assert.deepEqual(permissionRestartGuardianRenderedTerminalFailures(terminal), []);
  assert.equal(permissionRestartGuardianTerminalDecision({ surface: terminal, ledger: ledger() }, seedOwner), "pass");
  for (const [field, mutate] of [
    ["composer.run_target", changed => changed.composer.run_target.expectedState.kind = "running"],
    ["composer.run_target", changed => changed.composer.run_target.expectedState.latestTurnId = SEED_TURN_ID],
    ["session_usage.text", changed => changed.session_usage.text = "このチャットの累計: 6 トークン"],
    ["session_usage.title", changed => changed.session_usage.title = "seed usage"],
    ["session_usage.state", changed => changed.session_usage.state = "missing"],
    ["prompt.value", changed => changed.prompt.value = PERMISSION_RESTART_GUARDIAN_TASK_PROMPT],
    ["assistants.text", changed => changed.assistants.pop()],
    ["assistants.text", changed => changed.assistants[1].text = "still streaming"],
    ["assistants.visible", changed => changed.assistants[1].visible = false],
  ]) {
    const stale = structuredClone(terminal);
    mutate(stale);
    assert.deepEqual(permissionRestartGuardianTerminalFailures(stale, seedOwner), []);
    assert.ok(permissionRestartGuardianRenderedTerminalFailures(stale).some(failure => failure.field === field), field);
    assert.equal(permissionRestartGuardianTerminalDecision({ surface: stale, ledger: ledger() }, seedOwner), "pending", field);
  }
});

test("permission restart Guardian canonical and provider failures remain failures when DOM is stale", () => {
  for (const mutate of [
    changed => changed.projection.transcript_rows[5].body = "unexpected canonical response",
    changed => changed.projection.transcript_rows.push({ row_kind: "error", body: "guardian request failed" }),
    changed => changed.projection.run_target.expectedState.admissionRevision = "8",
    changed => changed.projection.session_usage_state = "missing",
    changed => changed.projection.status_message = "guardian request failed: storage is busy",
    changed => changed.projection.run_status_key = "failed",
  ]) {
    const invalid = surface();
    invalid.composer.run_target.expectedState.kind = "running";
    invalid.assistants.pop();
    mutate(invalid);
    assert.equal(permissionRestartGuardianTerminalDecision({ surface: invalid, ledger: ledger() }, seedOwner), "fail");
  }
  const rejectedLedger = ledger();
  rejectedLedger[3].contract.pass = false;
  assert.equal(permissionRestartGuardianTerminalDecision({ surface: surface(), ledger: rejectedLedger }, seedOwner), "fail");
});

test("permission restart Guardian seed and restart stability wait for the same rendered seed", () => {
  const restored = surface({
    run_target: {
      sessionId: SESSION_ID,
      expectedState: { kind: "idle", latestTurnId: SEED_TURN_ID, admissionRevision: "6" },
    },
    transcript_rows: [
      { row_kind: "user", body: PERMISSION_RESTART_GUARDIAN_SEED_PROMPT },
      { row_kind: "work_summary_completed", body: "seed completed" },
      { row_kind: "assistant", body: PERMISSION_RESTART_GUARDIAN_SEED_RESPONSE },
    ],
  });
  const seedLedger = ledger().slice(0, 2);
  assert.equal(permissionRestartGuardianSeedTerminalDecision({ surface: restored, ledger: seedLedger }), "pass");
  let observedAt = 1_000;
  const decide = createPermissionRestartGuardianStableRestartDecision(seedOwner, 300, () => observedAt);
  assert.equal(decide({ surface: restored, ledger: seedLedger }), "pending");
  observedAt += 300;
  for (const mutate of [
    changed => changed.composer.run_target.expectedState.kind = "running",
    changed => changed.session_usage.text = "未計測",
    changed => changed.assistants = [],
  ]) {
    const stale = structuredClone(restored);
    mutate(stale);
    assert.equal(permissionRestartGuardianSeedTerminalDecision({ surface: stale, ledger: seedLedger }), "pending");
    assert.equal(decide({ surface: stale, ledger: seedLedger }), "pending");
  }
  assert.equal(decide({ surface: restored, ledger: seedLedger }), "pending");
  observedAt += 300;
  assert.equal(decide({ surface: restored, ledger: seedLedger }), "pass");
  const invalid = structuredClone(restored);
  invalid.projection.transcript_rows[2].body = "unexpected canonical seed";
  assert.equal(permissionRestartGuardianSeedTerminalDecision({ surface: invalid, ledger: seedLedger }), "fail");
  assert.equal(decide({ surface: invalid, ledger: seedLedger }), "fail");
});

test("permission restart Guardian requires one continuously stable restart owner", () => {
  let observedAt = 1_000;
  const decide = createPermissionRestartGuardianStableRestartDecision(
    seedOwner,
    300,
    () => observedAt,
  );
  const restored = surface({
    run_target: {
      sessionId: SESSION_ID,
      expectedState: {
        kind: "idle",
        latestTurnId: SEED_TURN_ID,
        admissionRevision: "6",
      },
    },
    transcript_rows: [
      { row_kind: "user", body: PERMISSION_RESTART_GUARDIAN_SEED_PROMPT },
      { row_kind: "work_summary_completed", body: "seed completed" },
      { row_kind: "assistant", body: PERMISSION_RESTART_GUARDIAN_SEED_RESPONSE },
    ],
  });
  const seedLedger = ledger().slice(0, 2);
  assert.equal(decide({ surface: restored, ledger: seedLedger }), "pending");
  observedAt += 299;
  assert.equal(decide({ surface: restored, ledger: seedLedger }), "pending");
  observedAt += 1;
  assert.equal(decide({ surface: restored, ledger: seedLedger }), "pass");

  const drift = structuredClone(restored);
  drift.projection.run_target.expectedState.latestTurnId = TASK_TURN_ID;
  assert.equal(decide({ surface: drift, ledger: seedLedger }), "fail");
});

test("permission restart Guardian pressure overlaps review and then settles every started poll", () => {
  const exact = {
    found: true,
    workers: 8,
    minimumCompleted: 512,
    maxIterationsPerWorker: 4096,
    started: 640,
    completed: 640,
    inflight: 0,
    errors: [],
    stopRequested: true,
    exhausted: false,
    settled: true,
  };
  assert.deepEqual(permissionRestartGuardianPressureFailures(exact), []);
  assert.ok(permissionRestartGuardianPressureFailures({
    ...exact,
    completed: 639,
  }).includes("pressure-cardinality-mismatch"));
  assert.ok(permissionRestartGuardianPressureFailures({
    ...exact,
    errors: ["desktop_state rejected"],
  }).includes("pressure-command-error"));
  assert.ok(permissionRestartGuardianPressureFailures({
    ...exact,
    settled: false,
    inflight: 1,
  }).includes("pressure-not-settled"));

  const overlap = {
    ...exact,
    started: 648,
    completed: 640,
    inflight: 8,
    stopRequested: false,
    settled: false,
  };
  assert.deepEqual(permissionRestartGuardianPressureOverlapFailures(overlap), []);
  assert.ok(permissionRestartGuardianPressureOverlapFailures({
    ...overlap,
    inflight: 0,
  }).includes("pressure-not-active-at-guardian-review"));
});
